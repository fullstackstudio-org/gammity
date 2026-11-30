//! The JSON diff of two configs that an audit record carries.
//!
//! The configs arrive unredacted, because a changed secret must be noticed. Both are
//! redacted with [`gammity_config::redact`] (the same rules as `GET /config`) and walked in
//! parallel with their raw twins: the raw values decide *whether* something changed, only the
//! redacted values are ever emitted. A secret that changed therefore shows as
//! `"***" -> "***"` with `changed: true`.
//!
//! List entries that all have a unique `id` (or `name`) are matched by it, so inserting or
//! removing a stream does not look like a change of every stream after it; a path addresses
//! them as `streams[main].enabled`. Other lists are compared by position, and lists of plain
//! values as one value.

use serde_json::{Map, Value};

use super::record::AuditChange;

/// Most changes one record lists.
pub const MAX_CHANGES: usize = 200;
/// Most bytes of JSON the changes of one record take.
pub const MAX_BYTES: usize = 64 * 1024;
/// A single value longer than this (serialized) is replaced by a note.
const MAX_VALUE_BYTES: usize = 8 * 1024;

/// The result of [`diff`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diff {
    /// The changes, in document order, as many as the caps allow.
    pub changes: Vec<AuditChange>,
    /// There were more changes than `changes` holds.
    pub truncated: bool,
}

/// What changed from `before` to `after` (both unredacted canonical config JSON).
#[must_use]
pub fn diff(before: &Value, after: &Value) -> Diff {
    let mut red_before = before.clone();
    let mut red_after = after.clone();
    gammity_config::redact::redact(&mut red_before);
    gammity_config::redact::redact(&mut red_after);
    let mut walk = Walk::default();
    walk.node(
        "",
        Pair {
            raw: Some(before),
            red: Some(&red_before),
        },
        Pair {
            raw: Some(after),
            red: Some(&red_after),
        },
    );
    Diff {
        changes: walk.changes,
        truncated: walk.truncated,
    }
}

/// A value with its redacted twin.
#[derive(Clone, Copy)]
struct Pair<'a> {
    raw: Option<&'a Value>,
    red: Option<&'a Value>,
}

#[derive(Default)]
struct Walk {
    changes: Vec<AuditChange>,
    bytes: usize,
    truncated: bool,
}

impl Walk {
    fn push(&mut self, path: &str, before: Option<&Value>, after: Option<&Value>, secret: bool) {
        if self.truncated {
            return;
        }
        let change = AuditChange {
            path: path.to_owned(),
            before: before.map(capped),
            after: after.map(capped),
            changed: secret,
        };
        let size = serde_json::to_string(&change).map_or(0, |s| s.len());
        if self.changes.len() >= MAX_CHANGES || self.bytes + size > MAX_BYTES {
            self.truncated = true;
            return;
        }
        self.bytes += size;
        self.changes.push(change);
    }

    fn node(&mut self, path: &str, a: Pair<'_>, b: Pair<'_>) {
        match (a.raw, b.raw) {
            (None, None) => {}
            (Some(x), Some(y)) if x == y => {}
            (Some(Value::Object(ra)), Some(Value::Object(rb))) => {
                let (da, db) = (obj(a.red), obj(b.red));
                for (key, va) in ra {
                    let child = join(path, key);
                    let pa = Pair {
                        raw: Some(va),
                        red: da.and_then(|m| m.get(key)),
                    };
                    let pb = Pair {
                        raw: rb.get(key),
                        red: db.and_then(|m| m.get(key)),
                    };
                    self.node(&child, pa, pb);
                }
                for (key, vb) in rb {
                    if !ra.contains_key(key) {
                        let pb = Pair {
                            raw: Some(vb),
                            red: db.and_then(|m| m.get(key)),
                        };
                        self.node(
                            &join(path, key),
                            Pair {
                                raw: None,
                                red: None,
                            },
                            pb,
                        );
                    }
                }
            }
            (Some(Value::Array(ra)), Some(Value::Array(rb))) => self.arrays(path, a, ra, b, rb),
            // The first (or last) entry of a list that was absent: still entries, not a list.
            (None, Some(Value::Array(rb))) => self.arrays(path, a, &[], b, rb),
            (Some(Value::Array(ra)), None) => self.arrays(path, a, ra, b, &[]),
            (x, y) => {
                // A leaf, or a value added, removed or of another type.
                let secret = x.is_some() && y.is_some() && a.red == b.red;
                self.push(path, a.red, b.red, secret);
            }
        }
    }

    fn arrays(&mut self, path: &str, a: Pair<'_>, ra: &[Value], b: Pair<'_>, rb: &[Value]) {
        let (da, db) = (arr(a.red), arr(b.red));
        if ra.iter().chain(rb).all(is_plain) {
            // A list of plain values is one value.
            let secret = a.red == b.red;
            self.push(path, a.red, b.red, secret);
            return;
        }
        if let (Some(ka), Some(kb)) = (keys(ra), keys(rb)) {
            for (i, key) in ka.iter().enumerate() {
                let child = format!("{path}[{key}]");
                let pa = Pair {
                    raw: ra.get(i),
                    red: at(da, i),
                };
                match kb.iter().position(|k| k == key) {
                    Some(j) => {
                        let pb = Pair {
                            raw: rb.get(j),
                            red: at(db, j),
                        };
                        self.node(&child, pa, pb);
                    }
                    None => self.node(
                        &child,
                        pa,
                        Pair {
                            raw: None,
                            red: None,
                        },
                    ),
                }
            }
            for (j, key) in kb.iter().enumerate() {
                if !ka.contains(key) {
                    let pb = Pair {
                        raw: rb.get(j),
                        red: at(db, j),
                    };
                    self.node(
                        &format!("{path}[{key}]"),
                        Pair {
                            raw: None,
                            red: None,
                        },
                        pb,
                    );
                }
            }
            // The entries both have, in a different order.
            let common_a: Vec<&String> = ka.iter().filter(|k| kb.contains(k)).collect();
            let common_b: Vec<&String> = kb.iter().filter(|k| ka.contains(k)).collect();
            if common_a != common_b {
                self.push(
                    &format!("{path} (order)"),
                    Some(&Value::from(
                        common_a.iter().map(|k| (*k).clone()).collect::<Vec<_>>(),
                    )),
                    Some(&Value::from(
                        common_b.iter().map(|k| (*k).clone()).collect::<Vec<_>>(),
                    )),
                    false,
                );
            }
            return;
        }
        for i in 0..ra.len().max(rb.len()) {
            let child = format!("{path}[{i}]");
            let pa = Pair {
                raw: ra.get(i),
                red: at(da, i),
            };
            let pb = Pair {
                raw: rb.get(i),
                red: at(db, i),
            };
            self.node(&child, pa, pb);
        }
    }
}

/// The `i`th entry of an optional list.
fn at(list: Option<&[Value]>, i: usize) -> Option<&Value> {
    list.and_then(|l| l.get(i))
}

fn obj(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

fn arr(value: Option<&Value>) -> Option<&[Value]> {
    value.and_then(Value::as_array).map(Vec::as_slice)
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn is_plain(value: &Value) -> bool {
    !matches!(value, Value::Object(_) | Value::Array(_))
}

/// The keys of the entries of a list: their `id`, else their `name`; `None` unless every
/// entry has one and no two are alike.
fn keys(list: &[Value]) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::with_capacity(list.len());
    for entry in list {
        let map = entry.as_object()?;
        let key = ["id", "name"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))?;
        if out.iter().any(|k| k == key) {
            return None;
        }
        out.push(key.to_owned());
    }
    Some(out)
}

/// `value`, or a note when it is too large to keep.
fn capped(value: &Value) -> Value {
    let size = serde_json::to_string(value).map_or(0, |s| s.len());
    if size > MAX_VALUE_BYTES {
        Value::String(format!("<value of {size} bytes left out>"))
    } else {
        value.clone()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn paths(d: &Diff) -> Vec<&str> {
        d.changes.iter().map(|c| c.path.as_str()).collect()
    }

    #[test]
    fn equal_configs_have_no_changes() {
        let v = json!({ "a": 1, "streams": [{ "id": "x" }] });
        assert_eq!(diff(&v, &v), Diff::default());
    }

    #[test]
    fn a_change_an_addition_and_a_removal() {
        let before = json!({ "a": 1, "b": { "c": "x", "gone": true } });
        let after = json!({ "a": 2, "b": { "c": "x", "new": [1] } });
        let d = diff(&before, &after);
        assert_eq!(paths(&d), ["a", "b.gone", "b.new"]);
        assert_eq!(d.changes[0].before, Some(json!(1)));
        assert_eq!(d.changes[0].after, Some(json!(2)));
        assert_eq!(d.changes[1].before, Some(json!(true)));
        assert_eq!(d.changes[1].after, None);
        assert_eq!(d.changes[2].before, None);
        assert_eq!(d.changes[2].after, Some(json!([1])));
        assert!(!d.truncated);
    }

    #[test]
    fn list_entries_are_matched_by_id_or_name() {
        let before = json!({
            "streams": [{ "id": "a", "port": 1 }, { "id": "b", "port": 2 }],
            "users": [{ "name": "x", "role": "admin" }],
        });
        // `a` removed in front of `b`, `c` added, `b` changed, the user changed.
        let after = json!({
            "streams": [{ "id": "b", "port": 3 }, { "id": "c", "port": 4 }],
            "users": [{ "name": "x", "role": "observer" }],
        });
        let d = diff(&before, &after);
        assert_eq!(
            paths(&d),
            [
                "streams[a]",
                "streams[b].port",
                "streams[c]",
                "users[x].role"
            ]
        );
        assert_eq!(d.changes[0].after, None);
        assert_eq!(d.changes[2].before, None);
        assert_eq!(d.changes[2].after, Some(json!({ "id": "c", "port": 4 })));
    }

    #[test]
    fn the_first_entry_of_an_absent_list_is_an_entry() {
        let d = diff(
            &json!({}),
            &json!({ "streams": [{ "id": "a" }], "tags": ["x"] }),
        );
        assert_eq!(paths(&d), ["streams[a]", "tags"]);
        let d = diff(&json!({ "streams": [{ "id": "a" }] }), &json!({}));
        assert_eq!(paths(&d), ["streams[a]"]);
        assert_eq!(d.changes[0].after, None);
    }

    #[test]
    fn a_reordered_list_is_one_change() {
        let before = json!({ "inputs": [{ "id": "a" }, { "id": "b" }] });
        let after = json!({ "inputs": [{ "id": "b" }, { "id": "a" }] });
        let d = diff(&before, &after);
        assert_eq!(paths(&d), ["inputs (order)"]);
        assert_eq!(d.changes[0].before, Some(json!(["a", "b"])));
        assert_eq!(d.changes[0].after, Some(json!(["b", "a"])));
    }

    #[test]
    fn lists_without_keys_compare_by_position_and_plain_lists_as_one_value() {
        let before = json!({ "o": [{ "port": 1 }, { "port": 2 }], "tags": ["a", "b"] });
        let after = json!({ "o": [{ "port": 1 }, { "port": 9 }, { "port": 3 }], "tags": ["a"] });
        let d = diff(&before, &after);
        assert_eq!(paths(&d), ["o[1].port", "o[2]", "tags"]);
        assert_eq!(d.changes[2].before, Some(json!(["a", "b"])));
        assert_eq!(d.changes[2].after, Some(json!(["a"])));
    }

    #[test]
    fn a_changed_secret_is_marked_and_never_shown() {
        let before = json!({
            "users": [{ "name": "x", "password_hash": "old-hash", "role": "admin" }],
            "streams": [{ "id": "s", "inputs": [{ "id": "i", "url": "http://u:pw1@host/p?token=aaa" }] }],
        });
        let after = json!({
            "users": [{ "name": "x", "password_hash": "new-hash", "role": "admin" }],
            "streams": [{ "id": "s", "inputs": [{ "id": "i", "url": "http://u:pw2@host/p?token=bbb" }] }],
        });
        let d = diff(&before, &after);
        let text = serde_json::to_string(&d.changes).unwrap();
        for secret in ["old-hash", "new-hash", "pw1", "pw2", "aaa", "bbb"] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
        assert_eq!(
            paths(&d),
            ["streams[s].inputs[i].url", "users[x].password_hash"]
        );
        assert_eq!(d.changes[1].before, Some(json!("***")));
        assert_eq!(d.changes[1].after, Some(json!("***")));
        assert!(d.changes[1].changed);
        assert!(d.changes[1].changed);
    }

    #[test]
    fn a_new_secret_is_shown_as_the_placeholder() {
        let before = json!({ "api_tokens": [] });
        let after = json!({ "api_tokens": [{ "name": "ci", "token_hash": "deadbeef", "role": "observer" }] });
        let d = diff(&before, &after);
        assert_eq!(paths(&d), ["api_tokens[ci]"]);
        let text = serde_json::to_string(&d.changes).unwrap();
        assert!(!text.contains("deadbeef"), "{text}");
        assert!(text.contains("***"));
        assert!(!d.changes[0].changed);
    }

    #[test]
    fn plain_changes_are_not_marked() {
        let d = diff(&json!({ "a": "x" }), &json!({ "a": "y" }));
        assert!(!d.changes[0].changed);
    }

    #[test]
    fn the_number_of_changes_is_capped() {
        let before = json!({ "l": (0..500).map(|i| json!({ "id": format!("s{i}"), "v": 0 })).collect::<Vec<_>>() });
        let after = json!({ "l": (0..500).map(|i| json!({ "id": format!("s{i}"), "v": 1 })).collect::<Vec<_>>() });
        let d = diff(&before, &after);
        assert_eq!(d.changes.len(), MAX_CHANGES);
        assert!(d.truncated);
    }

    #[test]
    fn the_size_of_the_changes_is_capped() {
        let big = "x".repeat(6000);
        let mut before = Map::new();
        let mut after = Map::new();
        for i in 0..40 {
            before.insert(format!("k{i}"), json!(big));
            after.insert(format!("k{i}"), json!(format!("{big}y")));
        }
        let d = diff(&Value::Object(before), &Value::Object(after));
        assert!(d.truncated);
        let total: usize = d
            .changes
            .iter()
            .map(|c| serde_json::to_string(c).unwrap().len())
            .sum();
        assert!(total <= MAX_BYTES, "{total}");
        assert!(!d.changes.is_empty());
    }

    #[test]
    fn a_huge_value_is_replaced_by_a_note() {
        let big = "x".repeat(MAX_VALUE_BYTES + 10);
        let d = diff(&json!({}), &json!({ "a": big }));
        let after = d.changes[0].after.as_ref().unwrap().as_str().unwrap();
        assert!(after.starts_with("<value of "), "{after}");
    }
}
