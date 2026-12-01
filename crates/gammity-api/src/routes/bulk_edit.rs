//! The `edit` action of `POST /bulk/streams`: a list of operations applied to every selected
//! stream in one config change (task 18.3).
//!
//! - An operation is `set` or `unset` of a dotted `path` on the stream, or, with a `target`
//!   (`inputs`, `outputs`), of a path inside every item that `match` selects, or `add` of an
//!   item from a template, or `remove` of the items that `match` selects.
//! - Paths are checked against the config schema before anything runs (400 `unknown_path`).
//! - String values may hold per-stream placeholders (`{stream.id}`, `{stream.name}`, `{n}`
//!   and sums such as `{5000+n}`, see [`resolve`]).
//! - The change is made on the config document (as written, with Astra-style URL options
//!   expanded into their fields, the view the API shows) through [`mutate::edit_json`], so
//!   `match`, `set` and `unset` see what the client sees; a stream input whose URL fields are
//!   changed is written in the structured form. The stored secrets stay where they are, and a value that carries
//!   the `***` placeholder is refused, so a secret can never be copied from one stream to
//!   another. Everything is validated by the normal config parse, so a bad value for one
//!   stream refuses the whole change with that stream's path.
//! - Two outputs that would send to the same UDP destination or serve the same URL path after
//!   the change, and did not before it, refuse the change (409 `output_clash`).

#![allow(
    clippy::result_large_err,
    reason = "errors are ready HTTP responses handed straight back to axum, once per request"
)]

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use axum::http::StatusCode;
use axum::response::Response;
use gammity_config::MutationError;
use serde_json::{Map, Value};

use super::mutate;
use crate::dto::{BulkMissing, BulkOp, BulkOpKind, BulkSkip, BulkTarget};
use crate::router::fail;

/// A validated `edit`.
#[derive(Debug, Clone)]
pub(crate) struct Edit {
    ops: Vec<BulkOp>,
    on_missing: BulkMissing,
}

fn bad(message: impl AsRef<str>) -> Response {
    fail(
        StatusCode::BAD_REQUEST,
        "bad_request",
        message.as_ref(),
        &[],
    )
}

fn schema() -> &'static Value {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA.get_or_init(gammity_config::json_schema)
}

// -- Schema walk ---------------------------------------------------------------------------

/// Whether a schema node accepts any keys below it (free-form JSON).
fn is_open(node: &Value) -> bool {
    match node {
        Value::Bool(b) => *b,
        Value::Object(o) => {
            let free_type = o.get("type").is_none_or(|t| t.as_str() == Some("object"));
            free_type
                && ![
                    "properties",
                    "$ref",
                    "oneOf",
                    "anyOf",
                    "allOf",
                    "items",
                    "enum",
                    "const",
                ]
                .iter()
                .any(|k| o.contains_key(*k))
                && o.get("additionalProperties") != Some(&Value::Bool(false))
        }
        _ => false,
    }
}

/// Every schema node that `node` can be: `$ref`s followed, the variants of `oneOf`/`anyOf`/
/// `allOf` flattened (only the one named `tag` where variants are tagged by `type`).
fn flatten<'a>(node: &'a Value, tag: Option<&str>, out: &mut Vec<&'a Value>, depth: usize) {
    if depth > 16 {
        return;
    }
    let Some(object) = node.as_object() else {
        if node.as_bool() == Some(true) {
            out.push(node);
        }
        return;
    };
    if let Some(reference) = object.get("$ref").and_then(Value::as_str)
        && let Some(def) = schema().pointer(&format!(
            "/$defs/{}",
            reference.trim_start_matches("#/$defs/")
        ))
    {
        flatten(def, tag, out, depth + 1);
    }
    for combinator in ["oneOf", "anyOf", "allOf"] {
        for variant in object
            .get(combinator)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let own = variant
                .pointer("/properties/type/const")
                .and_then(Value::as_str);
            if let (Some(want), Some(have)) = (tag, own)
                && want != have
            {
                continue;
            }
            flatten(variant, tag, out, depth + 1);
        }
    }
    out.push(node);
}

/// The nodes that the key `key` can be below `candidates`.
fn step<'a>(candidates: &[&'a Value], key: &str) -> Vec<&'a Value> {
    let mut out = Vec::new();
    for node in candidates {
        let Some(object) = node.as_object() else {
            if node.as_bool() == Some(true) {
                out.push(*node);
            }
            continue;
        };
        if let Some(property) = object
            .get("properties")
            .and_then(Value::as_object)
            .and_then(|p| p.get(key))
        {
            flatten(property, None, &mut out, 0);
        } else if let Some(values) = object.get("additionalProperties")
            && (values.is_object() || values.as_bool() == Some(true))
        {
            flatten(values, None, &mut out, 0);
        } else if is_open(node) {
            out.push(*node);
        }
    }
    out
}

fn stream_nodes() -> Vec<&'static Value> {
    let mut out = Vec::new();
    if let Some(stream) = schema().pointer("/$defs/Stream") {
        flatten(stream, None, &mut out, 0);
    }
    out
}

/// The schema nodes of the items of `target`, only the variant `tag` when given.
fn item_nodes(target: BulkTarget, tag: Option<&str>) -> Vec<&'static Value> {
    let list = match target {
        BulkTarget::Inputs => "inputs",
        BulkTarget::Outputs => "outputs",
    };
    let mut out = Vec::new();
    if let Some(items) = schema().pointer(&format!("/$defs/Stream/properties/{list}/items")) {
        flatten(items, tag, &mut out, 0);
    }
    out
}

/// The `type` values the items of `target` can have.
fn item_types(target: BulkTarget) -> Vec<String> {
    let mut types: Vec<String> = item_nodes(target, None)
        .into_iter()
        .filter_map(|n| n.pointer("/properties/type/const").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();
    types.sort();
    types.dedup();
    types
}

/// Whether `segments` is a setting below any of `roots`.
fn path_known(roots: &[&Value], segments: &[&str]) -> bool {
    let mut current = roots.to_vec();
    for segment in segments {
        current = step(&current, segment);
        if current.is_empty() {
            return false;
        }
    }
    true
}

// -- Validation of the request -------------------------------------------------------------

/// Whether a value anywhere in `value` is the secret placeholder.
fn holds_placeholder(value: &Value) -> bool {
    match value {
        Value::String(s) => s == gammity_config::redact::REDACTED,
        Value::Array(items) => items.iter().any(holds_placeholder),
        Value::Object(map) => map.values().any(holds_placeholder),
        _ => false,
    }
}

fn segments_of(path: &str) -> Result<Vec<&str>, String> {
    let segments: Vec<&str> = path.split('.').collect();
    let clean = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    };
    if segments.iter().all(|s| clean(s)) {
        Ok(segments)
    } else {
        Err(format!(
            "'{path}' is not a path: use setting names separated by dots (processing.psi.tot)"
        ))
    }
}

/// Checks the operations of a request.
pub(crate) fn prepare(ops: &[BulkOp], on_missing: BulkMissing) -> Result<Edit, Response> {
    if ops.is_empty() {
        return Err(bad("edit needs at least one operation in \"operations\""));
    }
    for (i, op) in ops.iter().enumerate() {
        check(op).map_err(|e| e.into_response(i))?;
    }
    Ok(Edit {
        ops: ops.to_vec(),
        on_missing,
    })
}

/// A problem with one operation.
enum OpProblem {
    Bad(String),
    UnknownPath(String),
}

impl OpProblem {
    fn into_response(self, index: usize) -> Response {
        match self {
            Self::Bad(m) => bad(format!("operations[{index}]: {m}")),
            Self::UnknownPath(m) => fail(
                StatusCode::BAD_REQUEST,
                "unknown_path",
                &format!("operations[{index}]: {m}"),
                &[],
            ),
        }
    }
}

fn check(op: &BulkOp) -> Result<(), OpProblem> {
    let b = |m: &str| OpProblem::Bad(m.to_owned());
    if let Some(v) = &op.value
        && holds_placeholder(v)
    {
        return Err(b(
            "the value holds the secret placeholder \"***\": a bulk edit never copies secrets; \
             give the real value",
        ));
    }
    if op
        .matches
        .as_ref()
        .is_some_and(|m| holds_placeholder(&Value::Object(m.clone())))
    {
        return Err(b("\"match\" must not use the secret placeholder \"***\""));
    }
    let Some(target) = op.target else {
        if op.matches.is_some() {
            return Err(b("\"match\" needs a \"target\" (inputs or outputs)"));
        }
        let path = match op.op {
            BulkOpKind::Set | BulkOpKind::Unset => op
                .path
                .as_deref()
                .ok_or_else(|| b("set and unset need a \"path\""))?,
            BulkOpKind::Add | BulkOpKind::Remove => {
                return Err(b("add and remove need a \"target\" (inputs or outputs)"));
            }
        };
        if op.op == BulkOpKind::Set && op.value.is_none() {
            return Err(b("set needs a \"value\" (use unset to clear a setting)"));
        }
        if op.op == BulkOpKind::Unset && op.value.is_some() {
            return Err(b("unset takes no \"value\""));
        }
        let segments = segments_of(path).map_err(OpProblem::Bad)?;
        if segments == ["id"] {
            return Err(b(
                "the id of a stream cannot be changed in bulk; rename it instead",
            ));
        }
        if !path_known(&stream_nodes(), &segments) {
            return Err(OpProblem::UnknownPath(format!(
                "unknown path '{path}': a stream has no such setting"
            )));
        }
        return Ok(());
    };
    let noun = match target {
        BulkTarget::Inputs => "input",
        BulkTarget::Outputs => "output",
    };
    let tag = match op.matches.as_ref().and_then(|m| m.get("type")) {
        None => None,
        Some(Value::String(t)) => {
            if !item_types(target).contains(t) {
                return Err(OpProblem::Bad(format!(
                    "unknown {noun} type '{t}'; use one of {}",
                    item_types(target).join(", ")
                )));
            }
            Some(t.as_str())
        }
        Some(_) => return Err(OpProblem::Bad("match.type must be a string".to_owned())),
    };
    match op.op {
        BulkOpKind::Set | BulkOpKind::Unset => {
            let path = op
                .path
                .as_deref()
                .ok_or_else(|| b("set and unset need a \"path\""))?;
            if op.op == BulkOpKind::Set && op.value.is_none() {
                return Err(b("set needs a \"value\" (use unset to clear a setting)"));
            }
            if op.op == BulkOpKind::Unset && op.value.is_some() {
                return Err(b("unset takes no \"value\""));
            }
            let segments = segments_of(path).map_err(OpProblem::Bad)?;
            if !path_known(&item_nodes(target, tag), &segments) {
                return Err(OpProblem::UnknownPath(format!(
                    "unknown path '{path}': {} have no such setting",
                    tag.map_or_else(|| format!("{noun}s"), |t| format!("{t} {noun}s"))
                )));
            }
        }
        BulkOpKind::Add => {
            if op.path.is_some() || op.matches.is_some() {
                return Err(b(
                    "add takes a \"value\" (the new item) and no path or match",
                ));
            }
            let Some(Value::Object(item)) = &op.value else {
                return Err(b("add needs a \"value\": the new item as an object"));
            };
            match item.get("type") {
                Some(Value::String(t)) if item_types(target).contains(t) => {}
                _ => {
                    return Err(OpProblem::Bad(format!(
                        "the new {noun} needs a \"type\": one of {}",
                        item_types(target).join(", ")
                    )));
                }
            }
            // A missing id is made per stream when the item is added (its type, and `-2` ...
            // where the stream has one already); an id that is given must be a string.
            if item.get("id").is_some_and(|id| !id.is_string()) {
                return Err(OpProblem::Bad(format!(
                    "the new {noun} needs an \"id\" as text (it may use {{stream.id}}, or leave it out)"
                )));
            }
        }
        BulkOpKind::Remove => {
            if op.path.is_some() || op.value.is_some() {
                return Err(b("remove takes only a \"match\""));
            }
            if op.matches.as_ref().is_none_or(Map::is_empty) {
                return Err(OpProblem::Bad(format!(
                    "remove needs a non-empty \"match\" (to remove every {noun}, match their ids)"
                )));
            }
        }
    }
    Ok(())
}

// -- Placeholders --------------------------------------------------------------------------

struct Ctx<'a> {
    id: &'a str,
    name: &'a str,
    n: usize,
}

/// One `{...}` that is a placeholder, resolved.
enum Piece {
    Text(String),
    Number(i64),
}

/// Resolves the placeholders of a template value for one stream. A placeholder is
/// `{stream.id}`, `{stream.name}` (the id when the stream has no name), `{n}` (0-based
/// position of the stream in `ids`), or a sum or difference with an `n` term (`{5000+n}`,
/// `{n+1}`, `{port-n}`); a name in a sum is a number next to it in `siblings`. A string that
/// is only such a sum becomes a number. Other braces are left as they are (config values use
/// `{id}` themselves).
fn resolve(value: &Value, ctx: &Ctx<'_>, siblings: &Map<String, Value>) -> Result<Value, String> {
    match value {
        Value::String(s) => resolve_str(s, ctx, siblings),
        Value::Array(items) => items
            .iter()
            .map(|v| resolve(v, ctx, siblings))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                // Names inside a nested object are resolved against that object.
                let inner = v.as_object().unwrap_or(siblings);
                out.insert(k.clone(), resolve(v, ctx, inner)?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

fn resolve_str(s: &str, ctx: &Ctx<'_>, siblings: &Map<String, Value>) -> Result<Value, String> {
    let mut out = String::new();
    let mut rest = s;
    let mut only: Option<i64> = None;
    let mut pieces = 0;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}').map(|c| open + c) else {
            break;
        };
        let expr = &rest[open + 1..close];
        match evaluate(expr, ctx, siblings)? {
            Some(piece) => {
                out.push_str(&rest[..open]);
                pieces += 1;
                match piece {
                    Piece::Text(t) => out.push_str(&t),
                    Piece::Number(n) => {
                        only = Some(n);
                        out.push_str(&n.to_string());
                    }
                }
            }
            None => out.push_str(&rest[..=close]),
        }
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    if pieces == 1
        && let Some(n) = only
        && s.starts_with('{')
        && s.ends_with('}')
        && s.matches('{').count() == 1
    {
        return Ok(Value::from(n));
    }
    Ok(Value::String(out))
}

/// `Ok(None)`: not a placeholder, leave the text.
fn evaluate(
    expr: &str,
    ctx: &Ctx<'_>,
    siblings: &Map<String, Value>,
) -> Result<Option<Piece>, String> {
    let expr = expr.trim();
    match expr {
        "stream.id" => return Ok(Some(Piece::Text(ctx.id.to_owned()))),
        "stream.name" => return Ok(Some(Piece::Text(ctx.name.to_owned()))),
        _ => {}
    }
    if expr.is_empty()
        || !expr
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-' | ' '))
    {
        return Ok(None);
    }
    // Terms with the sign in front of each.
    let mut terms: Vec<(i64, &str)> = Vec::new();
    let mut sign = 1;
    let mut start = 0;
    let bytes = expr.as_bytes();
    for (i, byte) in bytes.iter().enumerate() {
        if matches!(byte, b'+' | b'-') {
            let term = expr[start..i].trim();
            if !term.is_empty() {
                terms.push((sign, term));
            } else if i != 0 {
                return Ok(None);
            }
            sign = if *byte == b'+' { 1 } else { -1 };
            start = i + 1;
        }
    }
    let last = expr[start..].trim();
    if last.is_empty() {
        return Ok(None);
    }
    terms.push((sign, last));
    if !terms.iter().any(|(_, t)| *t == "n") {
        return Ok(None);
    }
    let mut sum: i64 = 0;
    for (sign, term) in terms {
        let value = if term == "n" {
            i64::try_from(ctx.n).map_err(|_| "too many streams".to_owned())?
        } else if let Ok(number) = term.parse::<i64>() {
            number
        } else {
            siblings.get(term).and_then(Value::as_i64).ok_or_else(|| {
                format!("placeholder {{{expr}}}: '{term}' is not a number next to it")
            })?
        };
        sum = sum.saturating_add(sign * value);
    }
    Ok(Some(Piece::Number(sum)))
}

// -- Applying ------------------------------------------------------------------------------

/// The object that holds the last segment of `segments` below `root`, when it exists.
fn parent_of<'a>(root: &'a Value, segments: &[&str]) -> Option<&'a Map<String, Value>> {
    let mut node = root;
    for s in &segments[..segments.len() - 1] {
        node = node.get(*s)?;
    }
    node.as_object()
}

fn set_at(root: &mut Value, segments: &[&str], value: Value) -> Result<(), String> {
    let mut node = root;
    for (i, s) in segments.iter().enumerate() {
        let Some(map) = node.as_object_mut() else {
            return Err(format!("'{}' is not an object", segments[..i].join(".")));
        };
        if i + 1 == segments.len() {
            map.insert((*s).to_owned(), value);
            return Ok(());
        }
        node = map
            .entry((*s).to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    Ok(())
}

fn unset_at(root: &mut Value, segments: &[&str]) {
    let mut node = root;
    for s in &segments[..segments.len() - 1] {
        let Some(next) = node.get_mut(*s) else {
            return;
        };
        node = next;
    }
    if let Some(map) = node.as_object_mut() {
        map.shift_remove(segments[segments.len() - 1]);
    }
}

fn selects(item: &Value, matches: Option<&Map<String, Value>>) -> bool {
    matches.is_none_or(|m| m.iter().all(|(k, v)| item.get(k) == Some(v)))
}

fn describe(matches: Option<&Map<String, Value>>) -> String {
    matches.map_or_else(String::new, |m| {
        format!(" matching {}", Value::Object(m.clone()))
    })
}

/// One operation on one stream. `Ok(Some(why))`: it did nothing (a skip).
fn apply_op(
    stream: &mut Value,
    op: &BulkOp,
    ctx: &Ctx<'_>,
) -> Result<Option<String>, MutationError> {
    let rejected = |m: String| MutationError::rejected(422, "edit_failed", m);
    let Some(target) = op.target else {
        let path = op.path.as_deref().unwrap_or_default();
        let segments: Vec<&str> = path.split('.').collect();
        match op.op {
            BulkOpKind::Set => {
                let empty = Map::new();
                let siblings = parent_of(stream, &segments).unwrap_or(&empty).clone();
                let value = resolve(op.value.as_ref().unwrap_or(&Value::Null), ctx, &siblings)
                    .map_err(&rejected)?;
                set_at(stream, &segments, value).map_err(|e| {
                    rejected(format!("stream '{}': cannot set {path}: {e}", ctx.id))
                })?;
            }
            _ => unset_at(stream, &segments),
        }
        return Ok(None);
    };
    let (list, noun) = match target {
        BulkTarget::Inputs => ("inputs", "input"),
        BulkTarget::Outputs => ("outputs", "output"),
    };
    let Some(map) = stream.as_object_mut() else {
        return Ok(None);
    };
    let items = map
        .entry(list.to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    let Some(items) = items.as_array_mut() else {
        return Ok(None);
    };
    let matches = op.matches.as_ref();
    match op.op {
        BulkOpKind::Add => {
            let template = op.value.as_ref().unwrap_or(&Value::Null);
            let empty = Map::new();
            let mut item = resolve(template, ctx, template.as_object().unwrap_or(&empty))
                .map_err(&rejected)?;
            let given = item.get("id").and_then(Value::as_str).unwrap_or_default();
            if given.is_empty() {
                // No id: the type of the item, made unique among this stream's items.
                let taken: Vec<&str> = items
                    .iter()
                    .filter_map(|i| i.get("id").and_then(Value::as_str))
                    .collect();
                let base = gammity_config::ids::type_base(
                    item.get("type").and_then(Value::as_str).unwrap_or(noun),
                );
                let made = gammity_config::ids::unique_id(&base, taken);
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("id".to_owned(), Value::String(made));
                }
            }
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let id = id.as_str();
            if items
                .iter()
                .any(|i| i.get("id").and_then(Value::as_str) == Some(id))
            {
                return Ok(Some(format!("it already has {noun} '{id}'")));
            }
            items.push(item);
        }
        BulkOpKind::Remove => {
            let before = items.len();
            items.retain(|i| !selects(i, matches));
            if items.len() == before {
                return Ok(Some(format!("no {noun}{} to remove", describe(matches))));
            }
        }
        BulkOpKind::Set | BulkOpKind::Unset => {
            let path = op.path.as_deref().unwrap_or_default();
            let segments: Vec<&str> = path.split('.').collect();
            let mut hit = false;
            for item in items.iter_mut().filter(|i| selects(i, matches)) {
                hit = true;
                if op.op == BulkOpKind::Set {
                    let empty = Map::new();
                    let siblings = parent_of(item, &segments).unwrap_or(&empty).clone();
                    let value = resolve(op.value.as_ref().unwrap_or(&Value::Null), ctx, &siblings)
                        .map_err(&rejected)?;
                    set_at(item, &segments, value).map_err(|e| {
                        rejected(format!("stream '{}': cannot set {path}: {e}", ctx.id))
                    })?;
                } else {
                    unset_at(item, &segments);
                }
            }
            if !hit {
                return Ok(Some(format!("no {noun}{} to change", describe(matches))));
            }
        }
    }
    Ok(None)
}

/// What each enabled output binds, to find two that would take the same: owners by key.
fn bindings(root: &Value) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for stream in root
        .get("streams")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if stream.get("enabled") == Some(&Value::Bool(false)) {
            continue;
        }
        let sid = stream.get("id").and_then(Value::as_str).unwrap_or_default();
        for output in stream
            .get("outputs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if output.get("enabled") == Some(&Value::Bool(false)) {
                continue;
            }
            let text = |key: &str| match output.get(key) {
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            let key = match output.get("type").and_then(Value::as_str) {
                Some("udp") => format!("udp {}:{}", text("address"), text("port")),
                Some("srt") if output.get("mode").and_then(Value::as_str) == Some("listener") => {
                    format!("srt listener port {}", text("port"))
                }
                Some("http_ts" | "hls" | "dash" | "icecast") if output.get("path").is_some() => {
                    format!("url path {}", text("path").trim_end_matches('/'))
                }
                _ => continue,
            };
            let oid = output.get("id").and_then(Value::as_str).unwrap_or_default();
            out.entry(key).or_default().push(format!("{sid}/{oid}"));
        }
    }
    out
}

/// A clash that the change introduced, as a message.
fn new_clash(before: &Value, after: &Value) -> Option<String> {
    let was = bindings(before);
    let now = bindings(after);
    let clashes: Vec<String> = now
        .iter()
        .filter(|(key, owners)| {
            owners.len() > 1 && was.get(*key).is_none_or(|b| b.len() < owners.len())
        })
        .map(|(key, owners)| format!("{key} would be used by {}", owners.join(", ")))
        .collect();
    if clashes.is_empty() {
        None
    } else {
        Some(format!(
            "{}; nothing was changed. Give each stream its own, for example with {{n}} in the value",
            clashes.join("; ")
        ))
    }
}

/// Puts the id of the stream in the message of every problem of a stream (`streams[3]...`).
fn label(error: MutationError, order: &[String]) -> MutationError {
    let MutationError::Invalid(mut problems) = error else {
        return error;
    };
    for problem in &mut problems {
        let index = problem
            .path
            .strip_prefix("streams[")
            .and_then(|r| r.split_once(']'))
            .and_then(|(i, _)| i.parse::<usize>().ok());
        if let Some(id) = index.and_then(|i| order.get(i)) {
            problem.message = format!("stream '{id}': {}", problem.message);
        }
    }
    MutationError::Invalid(problems)
}

/// Makes the edit on the streams `ids` of `config`; the operations that did nothing for a
/// stream are put in `skipped`.
pub(crate) fn apply(
    config: &mut gammity_config::Draft,
    ids: &[String],
    edit: &Edit,
    skipped: &Mutex<Vec<BulkSkip>>,
) -> Result<(), MutationError> {
    let order: Vec<String> = config.streams.iter().map(|s| s.id.clone()).collect();
    let names: BTreeMap<String, String> = config
        .streams
        .iter()
        .map(|s| (s.id.clone(), s.name.clone().unwrap_or_else(|| s.id.clone())))
        .collect();
    mutate::edit_json(config, |next, original| {
        let mut skips: Vec<BulkSkip> = Vec::new();
        let streams = next
            .get_mut("streams")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| MutationError::rejected(404, "stream_not_found", "no streams"))?;
        for (n, id) in ids.iter().enumerate() {
            let Some(stream) = streams
                .iter_mut()
                .find(|s| s.get("id").and_then(Value::as_str) == Some(id.as_str()))
            else {
                continue;
            };
            let ctx = Ctx {
                id,
                name: names.get(id).map_or(id.as_str(), String::as_str),
                n,
            };
            for (i, op) in edit.ops.iter().enumerate() {
                if let Some(message) = apply_op(stream, op, &ctx)? {
                    skips.push(BulkSkip {
                        id: id.clone(),
                        operation: i,
                        message,
                    });
                }
            }
        }
        if edit.on_missing == BulkMissing::Error && !skips.is_empty() {
            let list: Vec<String> = skips
                .iter()
                .map(|s| format!("stream '{}': {}", s.id, s.message))
                .collect();
            return Err(MutationError::rejected(
                422,
                "no_match",
                format!("{}; nothing was changed", list.join("; ")),
            ));
        }
        if let Some(message) = new_clash(original, next) {
            return Err(MutationError::rejected(409, "output_clash", message));
        }
        *skipped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = skips;
        Ok(())
    })
    .map_err(|e| label(e, &order))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn ctx(n: usize) -> Ctx<'static> {
        Ctx {
            id: "news",
            name: "News 24",
            n,
        }
    }

    #[test]
    fn placeholders_resolve_per_stream() {
        let sib = json!({ "port": 5000 }).as_object().cloned().unwrap();
        let r = |s: &str, n: usize| resolve(&json!(s), &ctx(n), &sib).unwrap();
        assert_eq!(r("{5000+n}", 3), json!(5003));
        assert_eq!(r("{n}", 2), json!(2));
        assert_eq!(r("{port+n}", 4), json!(5004));
        assert_eq!(r("{n+1}", 0), json!(1));
        assert_eq!(r("{port-n}", 1), json!(4999));
        assert_eq!(r("239.1.0.{1+n}", 2), json!("239.1.0.3"));
        assert_eq!(r("/live/{stream.id}/{n}", 7), json!("/live/news/7"));
        assert_eq!(r("{stream.name}", 0), json!("News 24"));
        // Other braces are the config's own placeholders and stay.
        assert_eq!(r("/play/{id}", 1), json!("/play/{id}"));
        assert_eq!(r("{a-b}", 1), json!("{a-b}"));
        // A name that is not a number there is refused.
        assert!(resolve(&json!("{speed+n}"), &ctx(0), &sib).is_err());
        // Nested values are resolved too.
        assert_eq!(
            resolve(&json!({ "a": ["{1+n}"] }), &ctx(1), &sib).unwrap(),
            json!({ "a": [2] })
        );
    }

    #[test]
    fn the_schema_knows_which_paths_exist() {
        let known = |t: Option<BulkTarget>, tag: Option<&str>, path: &str| {
            let segments: Vec<&str> = path.split('.').collect();
            match t {
                None => path_known(&stream_nodes(), &segments),
                Some(t) => path_known(&item_nodes(t, tag), &segments),
            }
        };
        assert!(known(None, None, "processing.psi.tot"));
        assert!(known(None, None, "dvr"));
        assert!(!known(None, None, "processing.psi.nope"));
        assert!(!known(None, None, "nope"));
        let out = Some(BulkTarget::Outputs);
        assert!(known(out, Some("udp"), "cbr_kbps"));
        assert!(!known(out, Some("hls"), "cbr_kbps"));
        assert!(known(out, None, "cbr_kbps"));
        assert!(known(out, None, "filter.drop"));
        assert!(!known(out, None, "cbr"));
        let inp = Some(BulkTarget::Inputs);
        assert!(known(inp, Some("dvb"), "descramble"));
    }
}
