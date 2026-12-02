//! Pinning defaults the way the dashboard does (ui/src/lib/defaults.ts), on JSON, for tests: the
//! oracle that shows what "Pin all defaults" would write into a config. Not used at run time.

#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use serde_json::{Map, Value, json};

/// Settings that are never pinned: identity and switches.
const SKIP: &[&str] = &["id", "type", "enabled", "system", "$schema", "version"];
/// Tag keys of tagged unions.
const TAG_KEYS: &[&str] = &["type", "system"];
/// Schema types the dashboard draws with a control of their own, not as a plain value.
const SPECIAL: &[&str] = &[
    "Secret",
    "PidSelector",
    "RtpMode",
    "UnicablePosition",
    "HlsVariant",
    "Subtitles",
    "TsSubtitles",
    "Require2fa",
];

#[derive(Clone, Debug)]
pub enum Kind {
    Scalar,
    Array(Value),
    Map(Value),
    Object,
    Union(String, Vec<(String, Value)>),
    Other,
}

#[derive(Debug)]
pub struct Shape {
    pub kind: Kind,
    pub node: Value,
    pub nullable: bool,
}

#[derive(Debug)]
pub struct Schema {
    pub root: Value,
}

impl Schema {
    pub fn resolve(&self, node: &Value) -> (Value, Option<String>) {
        let Some(r) = node.get("$ref").and_then(Value::as_str) else {
            return (node.clone(), None);
        };
        let name = r.trim_start_matches("#/$defs/").to_owned();
        let Some(target) = self.root["$defs"].get(&name) else {
            return (node.clone(), None);
        };
        let mut merged = target.as_object().cloned().unwrap_or_default();
        for (k, v) in node.as_object().unwrap() {
            if k != "$ref" {
                merged.insert(k.clone(), v.clone());
            }
        }
        (Value::Object(merged), Some(name))
    }

    pub fn shape(&self, input: &Value) -> Shape {
        let (mut node, mut name) = self.resolve(input);
        let mut nullable = false;
        if let Some(any) = node.get("anyOf").and_then(Value::as_array) {
            let rest: Vec<&Value> = any.iter().filter(|n| n["type"] != "null").collect();
            if rest.len() + 1 == any.len() && rest.len() == 1 {
                nullable = true;
                let (inner, inner_name) = self.resolve(rest[0]);
                let mut merged = inner.as_object().cloned().unwrap_or_default();
                if let Some(d) = node.get("description") {
                    merged.insert("description".into(), d.clone());
                }
                if let Some(d) = node.get("default") {
                    merged.insert("default".into(), d.clone());
                }
                node = Value::Object(merged);
                name = inner_name;
            }
        }
        if let Some(types) = node.get("type").and_then(Value::as_array).cloned() {
            let rest: Vec<Value> = types.iter().filter(|t| *t != "null").cloned().collect();
            nullable = nullable || rest.len() != types.len();
            if rest.len() == 1 {
                node["type"] = rest[0].clone();
            }
        }
        let special = name.as_deref().is_some_and(|n| SPECIAL.contains(&n));
        let kind = if special {
            Kind::Other
        } else if node.get("enum").is_some() {
            Kind::Scalar
        } else if let Some(one) = node.get("oneOf").and_then(Value::as_array) {
            if one.iter().all(|n| n.get("const").is_some()) {
                Kind::Scalar
            } else {
                let tagged: Vec<Value> = one.iter().map(|n| self.resolve(n).0).collect();
                let key = TAG_KEYS.iter().find(|k| {
                    tagged.iter().all(|n| {
                        n["properties"]
                            .get(**k)
                            .and_then(|p| p.get("const"))
                            .is_some()
                    })
                });
                match key {
                    Some(k) => Kind::Union(
                        (*k).to_owned(),
                        tagged
                            .iter()
                            .map(|n| {
                                (
                                    n["properties"][*k]["const"].as_str().unwrap().to_owned(),
                                    n.clone(),
                                )
                            })
                            .collect(),
                    ),
                    None => Kind::Other,
                }
            }
        } else if node.get("anyOf").is_some() {
            Kind::Other
        } else {
            match node.get("type").and_then(Value::as_str) {
                Some("string" | "integer" | "number" | "boolean") => Kind::Scalar,
                Some("array") => Kind::Array(node.get("items").cloned().unwrap_or(json!({}))),
                Some("object") => {
                    if node.get("properties").is_some() {
                        Kind::Object
                    } else if let Some(a) =
                        node.get("additionalProperties").filter(|a| a.is_object())
                    {
                        Kind::Map(a.clone())
                    } else {
                        Kind::Other
                    }
                }
                _ => Kind::Other,
            }
        };
        Shape {
            kind,
            node,
            nullable,
        }
    }

    /// The default of `child` when it is a plain value or a list of plain values.
    pub fn writable(&self, child: &Value, key: &str) -> Option<Value> {
        if SKIP.contains(&key) {
            return None;
        }
        let shape = self.shape(child);
        let def = shape.node.get("default")?;
        match shape.kind {
            Kind::Scalar if !def.is_object() && !def.is_null() => Some(def.clone()),
            Kind::Array(_) => def
                .as_array()
                .filter(|a| !a.is_empty() && a.iter().all(|x| !x.is_object() && !x.is_array()))
                .map(|_| def.clone()),
            _ => None,
        }
    }

    /// Whether `child` means something next to the values in `obj` (`x-applies-when`).
    pub fn applies(
        &self,
        child: &Value,
        props: &Map<String, Value>,
        obj: &Map<String, Value>,
    ) -> bool {
        // What is left out follows a profile or `epg.defaults`: not the default.
        if child.get("x-inherits").is_some_and(|v| v == true) || !unset(obj.get("profile")) {
            return false;
        }
        let Some(when) = child.get("x-applies-when").and_then(Value::as_object) else {
            return true;
        };
        when.iter().all(|(tag_key, values)| {
            let tag_default = props
                .get(tag_key)
                .and_then(|p| self.resolve(p).0.get("default").cloned());
            let current = obj
                .get(tag_key)
                .cloned()
                .or(tag_default)
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            // `*` stands for any value that is set: "only with a `url`".
            values.as_array().is_some_and(|v| {
                v.iter().any(|x| x == current.as_str())
                    || (v.iter().any(|x| x == "*") && !unset(obj.get(tag_key)))
            })
        })
    }
}

pub fn unset(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null)) || v.and_then(Value::as_str) == Some("")
}

/// Pins into every setting under `value`; returns the paths it wrote.
fn pin(
    schema: &Schema,
    node: &Value,
    value: &mut Value,
    path: &str,
    create: &[String],
    single: bool,
    out: &mut Vec<String>,
) {
    let shape = schema.shape(node);
    match &shape.kind {
        Kind::Array(item) => {
            if let Value::Array(items) = value {
                for (i, x) in items.iter_mut().enumerate() {
                    pin(schema, item, x, &format!("{path}[{i}]"), create, false, out);
                }
            }
        }
        Kind::Map(item) => {
            if let Value::Object(map) = value {
                for (k, x) in map.iter_mut() {
                    pin(schema, item, x, &format!("{path}.{k}"), create, false, out);
                }
            }
        }
        Kind::Object | Kind::Union(..) => {
            let Value::Object(obj) = value else { return };
            let props: Map<String, Value> = match &shape.kind {
                Kind::Union(tag_key, variants) => {
                    let tag = obj.get(tag_key).and_then(Value::as_str).unwrap_or_default();
                    match variants.iter().find(|(t, _)| t == tag) {
                        Some((_, n)) => n["properties"].as_object().cloned().unwrap_or_default(),
                        None => return,
                    }
                }
                _ => shape.node["properties"]
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            };
            for (key, child) in &props {
                // What is left out follows another layer (a profile, `settings.*`, `epg.defaults`):
                // nothing below it is pinned.
                if SKIP.contains(&key.as_str())
                    || child.get("x-inherits").is_some_and(|v| v == true)
                {
                    continue;
                }
                let at = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                if unset(obj.get(key)) {
                    if !schema.applies(child, &props, obj) {
                        continue;
                    }
                    if let Some(def) = schema.writable(child, key) {
                        if allowed(key, obj) {
                            obj.insert(key.clone(), def);
                            out.push(at);
                        }
                        continue;
                    }
                    let child_shape = schema.shape(child);
                    // A section that is always there (`default: {}`), the file's own, not of a list entry.
                    let always = if path.is_empty() {
                        create.contains(key)
                    } else {
                        single
                            && !child_shape.nullable
                            && child_shape
                                .node
                                .get("default")
                                .is_some_and(Value::is_object)
                    };
                    if always && matches!(child_shape.kind, Kind::Object) {
                        let mut made = Value::Object(Map::new());
                        let before = out.len();
                        pin(schema, child, &mut made, &at, create, single, out);
                        if out.len() > before {
                            obj.insert(key.clone(), made);
                        }
                    }
                    continue;
                }
                let cur = obj.get_mut(key).unwrap();
                pin(schema, child, cur, &at, create, single, out);
            }
        }
        _ => {}
    }
}

/// `cbr_buffer_ms` needs `cbr_kbps`; `gop_s` and `gop_frames` exclude each other.
fn allowed(key: &str, obj: &Map<String, Value>) -> bool {
    match key {
        "cbr_buffer_ms" => !unset(obj.get("cbr_kbps")),
        "gop_s" => unset(obj.get("gop_frames")),
        "gop_frames" => unset(obj.get("gop_s")),
        _ => true,
    }
}

/// Pins like "Pin all defaults" and returns what it wrote.
pub fn pin_all(schema: &Schema, config: &mut Value) -> Vec<String> {
    let create: Vec<String> = schema.root["properties"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, n)| {
            let s = schema.shape(n);
            matches!(s.kind, Kind::Object) && !s.nullable
        })
        .map(|(k, _)| k.clone())
        .collect();
    let mut out = Vec::new();
    pin(
        schema,
        &schema.root.clone(),
        config,
        "",
        &create,
        true,
        &mut out,
    );
    out
}
