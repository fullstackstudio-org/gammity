//! The config document as the operator wrote it, and how changes reach it.
//!
//! The file on disk is the source of truth. A parsed [`Config`] forgets which values were
//! written down: a value equal to its default is not serialised, so writing the typed config
//! back would drop a setting the operator pinned on purpose (and every key would move to the
//! model's order). So the store keeps the parsed JSON document (key order preserved) next to
//! the typed config and writes *that* back:
//!
//! - A change made on the document itself ([`Draft::edit_document`]: `PUT /config`, the entity
//!   routes, bulk edit, renames, pinning defaults) is the new document as it is: what a request
//!   writes stays written, also when it equals the default, and what it removes is gone.
//! - A change made on the typed config (users, the cluster's shared config, the first start)
//!   reaches the document as a structural patch ([`rebase`]): only the paths whose canonical
//!   value changed are replaced, inserted or removed; everything else, including explicit
//!   defaults and key order, stays as it was.
//!
//! The document always loads to exactly the typed config the change produced; the store checks
//! that before it writes (see [`crate::store::ConfigStore::apply_mutation_as`]).

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};

use serde_json::{Map, Value};

use crate::model::Config;
use crate::rename::IdRename;
use crate::store::{ConfigProblem, MutationError};

/// The canonical JSON of a config (the form [`Config::to_canonical_json`] writes).
#[must_use]
pub fn canonical(config: &Config) -> Value {
    serde_json::to_value(config).unwrap_or(Value::Null)
}

/// The text of a document as the store writes it: two-space indent, trailing newline (the
/// style of [`Config::to_canonical_json`]).
#[must_use]
pub fn to_text(document: &Value) -> String {
    let mut text = serde_json::to_string_pretty(document).unwrap_or_default();
    text.push('\n');
    text
}

/// Whether two documents are the same, key order included (`==` on JSON values ignores the
/// order of object keys).
#[must_use]
pub fn same_order(a: &Value, b: &Value) -> bool {
    a == b && serde_json::to_string(a).ok() == serde_json::to_string(b).ok()
}

/// Sorts the keys of every object in `value` (for generated files whose order must not depend
/// on how the value was built).
pub fn sort_keys(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.sort_keys();
            for v in map.values_mut() {
                sort_keys(v);
            }
        }
        Value::Array(list) => list.iter_mut().for_each(sort_keys),
        _ => {}
    }
}

/// Keys that select the variant of an object (serde tags: `type`, `system`, ...). When one of
/// them changes, the object is another kind of thing and is taken as it is in `after`.
const TAGS: &[&str] = &["type", "system", "source", "as", "relation"];

/// The document `raw` (which loads to the canonical JSON `before`) changed so that it loads to
/// `after`: every subtree whose value is unchanged keeps its raw form (explicit defaults, key
/// order, Astra-style URLs), changed values are replaced, new keys are inserted next to the
/// keys they follow in `after`, and keys that `after` lacks are removed.
///
/// - Entries of a list are matched by `id` (or `name`); an entry without a match is taken as
///   it is in `after` (a renamed entry too: renames are made on the document, where the entry
///   keeps its own form). A list without such keys is taken as it is in `after` when it
///   changed.
/// - An object whose variant changes (a tag such as `type` or `system`) is taken as it is in
///   `after`, so no key of the old variant stays behind.
/// - An object that carries an Astra-style `url` and whose change touches the URL or a field
///   the URL stands for is taken as it is in `after` (the structured form), so no stale option
///   (a `#passphrase=...`) stays in the file.
pub fn rebase(raw: &mut Value, before: &Value, after: &Value) {
    if before == after {
        return;
    }
    match (&mut *raw, before, after) {
        (Value::Object(r), Value::Object(b), Value::Object(a))
            if !variant_changed(b, a) && !url_touched(r, b, a) =>
        {
            rebase_object(r, b, a);
            return;
        }
        (Value::Array(r), Value::Array(b), Value::Array(a)) if r.len() == b.len() => {
            if let (Some(kb), Some(ka)) = (keys_of(b), keys_of(a)) {
                rebase_keyed(r, b, a, &kb, &ka);
                return;
            }
        }
        _ => {}
    }
    *raw = after.clone();
}

fn variant_changed(b: &Map<String, Value>, a: &Map<String, Value>) -> bool {
    TAGS.iter().any(|t| b.get(*t) != a.get(*t))
}

/// Whether `r` carries a `url` and the change touches it or a value that is not written in
/// `r` itself (one the URL stands for).
fn url_touched(r: &Map<String, Value>, b: &Map<String, Value>, a: &Map<String, Value>) -> bool {
    if !r.get("url").is_some_and(Value::is_string) {
        return false;
    }
    b.get("url") != a.get("url")
        || b.keys()
            .filter(|k| !r.contains_key(k.as_str()))
            .any(|k| b.get(k.as_str()) != a.get(k.as_str()))
}

fn rebase_object(r: &mut Map<String, Value>, b: &Map<String, Value>, a: &Map<String, Value>) {
    for key in b.keys() {
        if !a.contains_key(key) {
            r.shift_remove(key);
        }
    }
    let keys: Vec<&String> = a.keys().collect();
    for (p, key) in keys.iter().enumerate() {
        let av = &a[key.as_str()];
        match (b.get(key.as_str()), r.get_mut(key.as_str())) {
            (Some(bv), Some(rv)) => rebase(rv, bv, av),
            // Written down although it is the default (the canonical form leaves it out): the
            // default was an object or a list, so the change is made inside it.
            (None, Some(rv)) => match (&*rv, av) {
                (Value::Object(_), Value::Object(_)) => rebase(rv, &Value::Object(Map::new()), av),
                (Value::Array(list), Value::Array(_)) if list.is_empty() => {
                    rebase(rv, &Value::Array(Vec::new()), av);
                }
                _ => *rv = av.clone(),
            },
            // Not written in this form (an expanded URL option): unchanged stays unwritten.
            (Some(bv), None) if bv == av => {}
            (_, None) => {
                let at = insert_position(r, &keys, p);
                r.shift_insert(at, (*key).clone(), av.clone());
            }
        }
    }
}

/// Where a new key `keys[p]` goes in `r`: after the nearest key before it (in `after`'s
/// order) that `r` has, else before the nearest one after it, else at the end.
fn insert_position(r: &Map<String, Value>, keys: &[&String], p: usize) -> usize {
    let index_of = |k: &str| r.keys().position(|x| x == k);
    if let Some(i) = keys[..p].iter().rev().find_map(|k| index_of(k)) {
        return i + 1;
    }
    keys[p + 1..]
        .iter()
        .find_map(|k| index_of(k))
        .unwrap_or(r.len())
}

/// A list whose entries have keys: an entry of `a` continues the entry of `b` with the same
/// key; any other entry is taken as it is in `a`.
fn rebase_keyed(r: &mut Vec<Value>, b: &[Value], a: &[Value], kb: &[String], ka: &[String]) {
    let index: HashMap<&str, usize> = kb
        .iter()
        .enumerate()
        .map(|(j, k)| (k.as_str(), j))
        .collect();
    let next: Vec<Value> = a
        .iter()
        .zip(ka)
        .map(|(av, k)| match index.get(k.as_str()) {
            Some(&j) => {
                let mut v = r[j].clone();
                rebase(&mut v, &b[j], av);
                v
            }
            None => av.clone(),
        })
        .collect();
    *r = next;
}

/// The `id` (else `name`) of every entry, when all entries are objects with a unique one. An
/// entry with a `relation` (of `nodes[]`) is keyed by relation and id: an upstream and a
/// downstream may share an id.
fn keys_of(list: &[Value]) -> Option<Vec<String>> {
    let field = ["id", "name"].into_iter().find(|f| {
        list.first()
            .is_some_and(|e| e.get(f).is_some_and(Value::is_string))
    })?;
    let keys: Vec<String> = list
        .iter()
        .map(|e| {
            let key = e.get(field).and_then(Value::as_str)?;
            Some(match e.get("relation").and_then(Value::as_str) {
                Some(relation) => format!("{relation}\u{1}{key}"),
                None => key.to_owned(),
            })
        })
        .collect::<Option<_>>()?;
    let mut seen = std::collections::HashSet::new();
    keys.iter().all(|k| seen.insert(k.as_str())).then_some(keys)
}

/// A change in the making: the typed config and the document it came from, kept in step.
///
/// It dereferences to the [`Config`], so a change can be made on the typed config as before;
/// such changes reach the document as a structural patch ([`rebase`]) when the document is
/// needed next. [`Draft::edit_document`] changes the document itself.
#[derive(Debug)]
pub struct Draft {
    config: Config,
    document: Value,
    /// The canonical JSON of the config the document loads to.
    synced: Value,
}

impl Draft {
    /// A draft of `config`, which `document` loads to.
    #[must_use]
    pub fn new(config: Config, document: Value) -> Self {
        let synced = canonical(&config);
        Self {
            config,
            document,
            synced,
        }
    }

    /// A draft of `config` without a document of its own (a new file): the canonical JSON.
    #[must_use]
    pub fn canonical(config: Config) -> Self {
        let document = canonical(&config);
        Self {
            synced: document.clone(),
            config,
            document,
        }
    }

    /// The typed config. Inside a change it is the view as changed so far, not yet resolved:
    /// a node added to `nodes[]` is not in its runtime list yet, and a runtime entry of a node
    /// that was changed is not written back yet (both happen with [`Draft::document`],
    /// [`Draft::into_parts`] or [`Config::resolve`]).
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The document with every change made so far.
    pub fn document(&mut self) -> &Value {
        self.sync();
        &self.document
    }

    /// Brings the document in step with changes made on the typed config.
    fn sync(&mut self) {
        // A typed change on an entry made from `nodes[]` goes back into its node, and a new
        // node reaches its runtime list.
        self.config.resolve();
        let now = canonical(&self.config);
        if now != self.synced {
            rebase(&mut self.document, &self.synced, &now);
            self.synced = now;
        }
    }

    /// Changes the document: `edit` gets the document to change and the unchanged original,
    /// both with Astra-style URL options expanded into the fields they stand for (the view the
    /// API shows). Secret placeholders ([`crate::redact::REDACTED`]) are restored from the
    /// original (`renames` says which entries got new ids, see
    /// [`crate::redact::restore_renamed`]). The result is applied to the document as written
    /// ([`rebase`]): what the edit leaves as it was keeps its form (an entry it did not touch
    /// keeps its URL), what it writes is written as it is (also a value equal to the default),
    /// and what it removes is removed. Parse errors and placeholders without a stored value are
    /// [`MutationError::Invalid`] with config paths; on any error nothing changes.
    pub fn edit_document<E>(&mut self, renames: &[IdRename], edit: E) -> Result<(), MutationError>
    where
        E: FnOnce(&mut Value, &Value) -> Result<(), MutationError>,
    {
        self.sync();
        let mut expanded = self.document.clone();
        let _ = crate::url_options::expand(&mut expanded);
        let mut next = expanded.clone();
        edit(&mut next, &expanded)?;
        let issues = crate::redact::restore_renamed(&mut next, &expanded, renames);
        if !issues.is_empty() {
            return Err(MutationError::Invalid(
                issues.iter().map(ConfigProblem::from_issue).collect(),
            ));
        }
        let mut document = self.document.clone();
        rebase(&mut document, &expanded, &next);
        self.replace_document(document)
    }

    /// Changes the document as it is written (no URL options expanded, no placeholders
    /// restored) and parses the result into the typed config. For changes that replace parts
    /// of the document with a given form (the shared config of a cluster).
    pub fn edit_document_raw<E>(&mut self, edit: E) -> Result<(), MutationError>
    where
        E: FnOnce(&mut Value) -> Result<(), MutationError>,
    {
        self.sync();
        let mut next = self.document.clone();
        edit(&mut next)?;
        self.replace_document(next)
    }

    /// The document, changed without parsing it again (tests of the store's checks).
    #[cfg(test)]
    pub(crate) fn document_mut(&mut self) -> &mut Value {
        self.sync();
        &mut self.document
    }

    /// Replaces the document (a restored version): the typed config becomes what it loads
    /// to. Secret placeholders are not restored; see [`Draft::edit_document`].
    pub fn replace_document(&mut self, document: Value) -> Result<(), MutationError> {
        let config = crate::load::parse_value(&document)
            .map_err(|e| MutationError::Invalid(ConfigProblem::from_error(&e)))?;
        self.synced = canonical(&config);
        self.config = config;
        self.document = document;
        Ok(())
    }

    /// The typed config and the document.
    #[must_use]
    pub fn into_parts(mut self) -> (Config, Value) {
        self.sync();
        (self.config, self.document)
    }
}

impl Deref for Draft {
    type Target = Config;

    fn deref(&self) -> &Config {
        &self.config
    }
}

impl DerefMut for Draft {
    fn deref_mut(&mut self) -> &mut Config {
        &mut self.config
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::needless_pass_by_value, clippy::unwrap_used)]

    use super::*;
    use serde_json::json;

    fn rebased(raw: Value, before: Value, after: Value) -> Value {
        let mut raw = raw;
        rebase(&mut raw, &before, &after);
        raw
    }

    fn keys(v: &Value) -> Vec<&str> {
        v.as_object().unwrap().keys().map(String::as_str).collect()
    }

    #[test]
    fn unchanged_parts_keep_their_explicit_defaults_and_order() {
        let raw = json!({ "z": 1, "flush_ms": 5, "a": { "x": true, "y": 2 } });
        let before = json!({ "z": 1, "a": { "y": 2 } });
        let after = json!({ "z": 1, "a": { "y": 3 } });
        let out = rebased(raw, before, after);
        assert_eq!(
            out,
            json!({ "z": 1, "flush_ms": 5, "a": { "x": true, "y": 3 } })
        );
        assert_eq!(keys(&out), ["z", "flush_ms", "a"]);
    }

    #[test]
    fn a_new_key_goes_next_to_the_key_it_follows() {
        let raw = json!({ "version": 1, "streams": [] });
        let before = json!({ "version": 1 });
        let after = json!({ "version": 1, "settings": { "a": 1 } });
        let out = rebased(raw, before, after);
        assert_eq!(keys(&out), ["version", "settings", "streams"]);
    }

    #[test]
    fn a_removed_value_is_removed() {
        let raw = json!({ "a": 1, "b": 2, "c": 3 });
        let out = rebased(
            raw,
            json!({ "a": 1, "b": 2, "c": 3 }),
            json!({ "a": 1, "c": 3 }),
        );
        assert_eq!(keys(&out), ["a", "c"]);
    }

    #[test]
    fn a_change_inside_an_explicit_default_object_keeps_its_keys() {
        let raw = json!({ "s": { "keep": 0 } });
        let out = rebased(raw, json!({}), json!({ "s": { "x": 1 } }));
        assert_eq!(out, json!({ "s": { "keep": 0, "x": 1 } }));
    }

    #[test]
    fn an_expanded_option_that_did_not_change_stays_unwritten() {
        let raw = json!({ "url": "udp://239.0.0.1:1#x=1" });
        let before = json!({ "address": "239.0.0.1", "x": 1 });
        let after = json!({ "address": "239.0.0.1", "x": 1, "name": "n" });
        let out = rebased(raw, before, after);
        assert_eq!(out, json!({ "url": "udp://239.0.0.1:1#x=1", "name": "n" }));
    }

    #[test]
    fn list_entries_are_matched_by_id() {
        let raw = json!([{ "id": "a", "p": 5 }, { "id": "b", "p": 5 }, { "id": "c", "p": 5 }]);
        let before = json!([{ "id": "a" }, { "id": "b" }, { "id": "c" }]);
        let after =
            json!([{ "id": "a" }, { "id": "new" , "q": 1 }, { "id": "c", "q": 2 }, { "id": "d" }]);
        // b removed and d added: d is new and takes nothing from b.
        let after_removed = json!([{ "id": "a" }, { "id": "c", "q": 2 }, { "id": "d" }]);
        let out = rebased(raw.clone(), before.clone(), after_removed);
        assert_eq!(
            out,
            json!([{ "id": "a", "p": 5 }, { "id": "c", "p": 5, "q": 2 }, { "id": "d" }])
        );
        let out = rebased(raw, before, after);
        assert_eq!(out[0], json!({ "id": "a", "p": 5 }));
        assert_eq!(out[1], json!({ "id": "new", "q": 1 }));
        assert_eq!(out[2], json!({ "id": "c", "p": 5, "q": 2 }));
    }

    #[test]
    fn an_entry_with_a_new_id_is_taken_as_it_is() {
        // Renames are made on the document itself; in a typed change a new id is a new entry.
        let raw = json!([{ "id": "a", "p": 5 }, { "id": "b", "p": 6 }]);
        let before = json!([{ "id": "a" }, { "id": "b", "p": 6 }]);
        let after = json!([{ "id": "x" }, { "id": "b", "p": 6 }]);
        let out = rebased(raw, before, after);
        assert_eq!(out, json!([{ "id": "x" }, { "id": "b", "p": 6 }]));
    }

    #[test]
    fn a_changed_list_without_keys_is_replaced() {
        let raw = json!([{ "t": "a", "e": 0 }, { "t": "b", "e": 0 }]);
        let before = json!([{ "t": "a" }, { "t": "b" }]);
        let after = json!([{ "t": "new" }, { "t": "a" }, { "t": "b", "f": 1 }]);
        let out = rebased(raw.clone(), before.clone(), after.clone());
        assert_eq!(out, after);
        // Unchanged, it keeps its form.
        assert_eq!(rebased(raw.clone(), before.clone(), before), raw);
    }

    #[test]
    fn a_change_of_variant_leaves_no_key_of_the_old_one() {
        // An output that becomes another type, with pinned keys of the old type.
        let raw = json!({ "outputs": [
            { "type": "udp", "id": "o", "address": "239.0.0.1", "port": 1234, "flush_ms": 5 }
        ] });
        let before = json!({ "outputs": [
            { "type": "udp", "id": "o", "address": "239.0.0.1", "port": 1234 }
        ] });
        let after = json!({ "outputs": [{ "type": "hls", "id": "o" }] });
        let out = rebased(raw, before, after.clone());
        assert_eq!(out, after);
        // A tune that becomes another delivery system.
        let raw = json!({ "tune": { "system": "dvbs", "frequency_mhz": 11000.0, "symbol_rate": 27500,
                                    "polarization": "h", "modulation": "qpsk" } });
        let before = json!({ "tune": { "system": "dvbs", "frequency_mhz": 11000.0,
                                       "symbol_rate": 27500, "polarization": "h" } });
        let after = json!({ "tune": { "system": "dvbt", "frequency_mhz": 506.0 } });
        assert_eq!(rebased(raw, before, after.clone()), after);
    }

    #[test]
    fn a_change_of_what_a_url_stands_for_writes_the_structured_form() {
        let raw = json!({ "type": "srt", "id": "s", "url": "srt://h:9000#passphrase=secret-1&latency=200",
                          "enabled": true });
        let before = json!({ "type": "srt", "id": "s", "host": "h", "port": 9000, "passphrase": "secret-1",
                    "latency_ms": 200 });
        // Untouched: the URL stays (also when another field changes).
        let renamed = json!({ "type": "srt", "id": "s", "host": "h", "port": 9000,
                              "passphrase": "secret-1", "latency_ms": 200, "name": "n" });
        let out = rebased(raw.clone(), before.clone(), renamed);
        assert_eq!(out["url"], raw["url"]);
        assert_eq!(out["name"], "n");
        assert_eq!(out["enabled"], true);
        // The passphrase changes: the structured form, without the old option.
        let after = json!({ "type": "srt", "id": "s", "host": "h", "port": 9000,
                            "passphrase": "secret-2", "latency_ms": 200 });
        let out = rebased(raw, before, after.clone());
        assert_eq!(out, after);
        assert!(!out.to_string().contains("secret-1"));
    }

    #[test]
    fn a_list_that_does_not_match_its_canonical_form_is_replaced() {
        let out = rebased(json!([1]), json!([1, 2]), json!([3]));
        assert_eq!(out, json!([3]));
    }

    #[test]
    fn same_order_sees_the_key_order() {
        let a = json!({ "a": 1, "b": 2 });
        let b: Value = serde_json::from_str(r#"{ "b": 2, "a": 1 }"#).unwrap();
        assert_eq!(a, b);
        assert!(!same_order(&a, &b));
        assert!(same_order(&a, &a.clone()));
    }
}
