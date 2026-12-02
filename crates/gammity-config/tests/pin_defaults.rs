//! "Pin defaults" of the dashboard writes the schema default into every empty setting. It must only
//! write what is valid for the object it writes into: an EPG source of type `xmltv` takes no
//! `schedule` or `days`, a source of type `eit` no `url`. The dashboard (ui/src/lib/defaults.ts)
//! does this from the schema: a setting carries `x-applies-when` (`{"type": ["eit"]}`) when it only
//! means something for some values of the object's discriminator.
//!
//! This file is the oracle for that: it pins like the dashboard does (same rules, on the JSON
//! schema of the config) into the example configs and into configs with every type of EPG source,
//! input and output, and requires that validation finds nothing it did not find before.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use gammity_config::{Severity, json_schema, parse_value, validate};
use serde_json::{Map, Value, json};

mod support;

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

#[derive(Clone)]
enum Kind {
    Scalar,
    Array(Value),
    Map(Value),
    Object,
    Union(String, Vec<(String, Value)>),
    Other,
}

struct Shape {
    kind: Kind,
    node: Value,
    nullable: bool,
}

struct Schema {
    root: Value,
}

impl Schema {
    fn resolve(&self, node: &Value) -> (Value, Option<String>) {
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

    fn shape(&self, input: &Value) -> Shape {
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
    fn writable(&self, child: &Value, key: &str) -> Option<Value> {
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
    fn applies(&self, child: &Value, props: &Map<String, Value>, obj: &Map<String, Value>) -> bool {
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

fn unset(v: Option<&Value>) -> bool {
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
                if SKIP.contains(&key.as_str()) {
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

fn errors_of(config: &Value) -> BTreeSet<(String, String)> {
    let parsed =
        parse_value(config).unwrap_or_else(|e| panic!("config must parse: {e}\n{config:#}"));
    validate(&parsed)
        .into_iter()
        .filter(|i| i.severity == Severity::Error)
        .map(|i| (i.path, i.message))
        .collect()
}

/// Pins like "Pin all defaults" and returns what it wrote.
fn pin_all(schema: &Schema, config: &mut Value) -> Vec<String> {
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

#[track_caller]
fn assert_pin_keeps_valid(name: &str, config: &Value) -> usize {
    let schema = Schema {
        root: json_schema(),
    };
    let before = errors_of(config);
    let mut pinned = config.clone();
    let written = pin_all(&schema, &mut pinned);
    let after = errors_of(&pinned);
    let new: Vec<_> = after.difference(&before).collect();
    assert!(
        new.is_empty(),
        "{name}: pinning defaults made the config invalid:\n{}\nwritten ({}): {:?}",
        new.iter()
            .map(|(p, m)| format!("  {p}: {m}"))
            .collect::<Vec<_>>()
            .join("\n"),
        written.len(),
        written
            .iter()
            .filter(|p| new.iter().any(|(e, _)| e
                .rsplit_once('.')
                .is_some_and(|(parent, _)| p.starts_with(parent))))
            .collect::<Vec<_>>(),
    );
    written.len()
}

/// A value for a required setting, enough to parse.
fn sample(schema: &Schema, node: &Value, key: &str) -> Value {
    let shape = schema.shape(node);
    if let Some(d) = shape.node.get("default") {
        return d.clone();
    }
    if let Some(e) = shape.node.get("enum").and_then(Value::as_array) {
        return e[0].clone();
    }
    if let Some(c) = shape
        .node
        .get("oneOf")
        .and_then(Value::as_array)
        .and_then(|o| o.first())
        .and_then(|o| o.get("const"))
    {
        return c.clone();
    }
    match shape.kind {
        Kind::Scalar => match shape.node["type"].as_str() {
            Some("integer" | "number") => json!(
                shape
                    .node
                    .get("minimum")
                    .and_then(Value::as_i64)
                    .unwrap_or(1)
            ),
            Some("boolean") => json!(false),
            _ => match key {
                "address" | "host" | "bind" | "group" => json!("239.1.1.1"),
                "url" | "uri" => json!("http://example.com/x"),
                "path" | "file" | "dir" => json!("/tmp/x"),
                _ => json!("x"),
            },
        },
        Kind::Array(_) => json!([]),
        Kind::Map(_) => json!({}),
        Kind::Object => build(schema, &shape.node, None),
        Kind::Union(_, variants) => build(schema, &variants[0].1, None),
        Kind::Other => json!(key),
    }
}

fn build(schema: &Schema, variant: &Value, tag: Option<(&str, &str)>) -> Value {
    let mut obj = Map::new();
    if let Some((k, v)) = tag {
        obj.insert(k.into(), json!(v));
    }
    let props = variant["properties"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    for key in variant["required"].as_array().cloned().unwrap_or_default() {
        let key = key.as_str().unwrap();
        if !obj.contains_key(key) {
            obj.insert(key.into(), sample(schema, &props[key], key));
        }
    }
    Value::Object(obj)
}

fn examples() -> Vec<(String, Value)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "json") {
            let text = std::fs::read_to_string(&path).unwrap();
            out.push((
                path.file_name().unwrap().to_string_lossy().into_owned(),
                serde_json::from_str(&text).unwrap(),
            ));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(out.len() >= 10, "the examples were not found");
    out
}

#[test]
fn pinning_the_example_configs_keeps_them_valid() {
    let mut total = 0;
    for (name, config) in examples() {
        total += assert_pin_keeps_valid(&name, &config);
    }
    assert!(total > 100, "pinning wrote only {total} defaults");
}

#[test]
fn pinning_a_config_with_every_epg_source_type_keeps_it_valid() {
    let mut c = support::base();
    c["adapters"] = json!([{
        "id": "ad0", "adapter": 0,
        "tune": { "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 8, "plp_id": 0 }
    }]);
    c["epg"] = json!({ "sources": [
        { "id": "x-url", "url": "https://example.com/guide.xml" },
        { "id": "x-path", "type": "xmltv", "path": "/var/lib/guide.xml" },
        { "id": "e-stream", "type": "eit", "stream": "a" },
        { "id": "e-adapter", "type": "eit", "adapter": "ad0" },
    ] });
    assert!(
        errors_of(&c).is_empty(),
        "the starting config is valid: {:?}",
        errors_of(&c)
    );
    assert_pin_keeps_valid("epg sources", &c);
    // The point of the schema annotation: a source gets only what is valid for its type.
    let schema = Schema {
        root: json_schema(),
    };
    let mut pinned = c.clone();
    pin_all(&schema, &mut pinned);
    let sources = pinned["epg"]["sources"].as_array().unwrap();
    for s in &sources[..2] {
        for key in [
            "schedule", "days", "tables", "services", "stream", "adapter", "input",
        ] {
            assert!(s.get(key).is_none(), "{key} pinned on an xmltv source: {s}");
        }
        assert!(
            s.get("refresh_s").is_some() && s.get("timeout_s").is_some(),
            "{s}"
        );
    }
    for s in &sources[2..] {
        for key in ["refresh_s", "timeout_s", "url", "path", "timezone"] {
            assert!(s.get(key).is_none(), "{key} pinned on an eit source: {s}");
        }
        assert!(
            s.get("schedule").is_some() && s.get("days").is_some() && s.get("tables").is_some(),
            "{s}"
        );
    }
}

#[test]
fn pinning_a_config_with_every_type_of_input_and_output_keeps_it_valid() {
    let schema = Schema {
        root: json_schema(),
    };
    let stream_node = schema
        .resolve(&schema.root["properties"]["streams"]["items"])
        .0;
    let mut checked = 0;
    let mut skipped = Vec::new();
    for (kind, list_key) in [("inputs", "input"), ("outputs", "output")] {
        let item = schema.resolve(&stream_node["properties"][kind]["items"]).0;
        let Kind::Union(tag_key, variants) = schema.shape(&item).kind else {
            panic!("{kind} is not a tagged union");
        };
        for (tag, variant) in variants {
            let mut c = support::base();
            let mut entry = build(&schema, &variant, Some((&tag_key, &tag)));
            entry["id"] = json!(format!("{list_key}-x"));
            c["streams"][0][kind].as_array_mut().unwrap().push(entry);
            // A sample the parser refuses (a setting with a format of its own) is no test of pinning.
            if parse_value(&c).is_err() {
                skipped.push(format!("{list_key} {tag}"));
                continue;
            }
            assert_pin_keeps_valid(&format!("{list_key} of type {tag}"), &c);
            checked += 1;
        }
    }
    assert!(
        checked >= 15,
        "only {checked} types were checked, skipped: {skipped:?}"
    );
}

#[test]
fn pinning_adapters_of_every_type_keeps_the_config_valid() {
    let dvbt2 = json!({ "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 8, "plp_id": 0 });
    let mut c = support::base();
    c["adapters"] = json!([
        { "id": "linux", "adapter": 0, "tune": dvbt2 },
        { "id": "sat", "type": "satip", "satip": { "host": "192.0.2.10" }, "tune": dvbt2 },
        { "id": "ci", "type": "ci", "adapter": 1, "multiplex": "m" },
    ]);
    if parse_value(&c).is_err() {
        // Without the SAT>IP and CI forms the linux one still counts.
        c["adapters"] = json!([{ "id": "linux", "adapter": 0, "tune": dvbt2 }]);
    }
    assert_pin_keeps_valid("adapters", &c);
}

#[test]
fn pin_all_writes_settings_update_api() {
    // `settings.update` is a section that is always there; pinning creates it when the file has none.
    let schema = Schema {
        root: json_schema(),
    };
    let mut c = support::base();
    assert!(c.get("settings").is_none());
    let written = pin_all(&schema, &mut c);
    assert!(
        written.iter().any(|p| p == "settings.update.api"),
        "{written:?}"
    );
    assert_eq!(c["settings"]["update"]["api"], json!(true));
    // A section of a list entry is not created: a stream keeps the sections it has.
    assert!(c["streams"][0].get("backup").is_none() && c["streams"][0].get("processing").is_none());
}

/// Pinning writes values equal to the defaults, so nothing that runs may change: the plan of a
/// pinned config is empty (no stream restarts, no section, no process restart).
#[track_caller]
fn assert_pin_changes_nothing_at_runtime(name: &str, config: &Value) {
    if let Some(message) = pin_runtime_change(name, config) {
        panic!("{message}");
    }
}

fn pin_runtime_change(name: &str, config: &Value) -> Option<String> {
    let schema = Schema {
        root: json_schema(),
    };
    let mut pinned = config.clone();
    let written = pin_all(&schema, &mut pinned);
    let before = parse_value(config).unwrap();
    let after = parse_value(&pinned).unwrap();
    let d = gammity_config::diff(&before, &after);
    let changed: Vec<String> = d
        .streams
        .iter()
        .filter(|s| s.change != gammity_config::StreamChange::Unchanged)
        .map(|s| format!("stream {} {:?}", s.id, s.change))
        .chain(
            d.sections
                .iter()
                .map(|s| format!("section {:?} {:?} {:?}", s.section, s.action, s.fields)),
        )
        .chain(
            d.multiplexes
                .iter()
                .filter(|m| m.change != gammity_config::MuxChange::Unchanged)
                .map(|m| format!("mux {}", m.id)),
        )
        .chain(
            d.adapters
                .iter()
                .map(|a| format!("adapter {} {:?}", a.id, a.change)),
        )
        .collect();
    if !changed.is_empty() {
        return Some(format!(
            "{name}: pinning {} defaults would change what runs:\n  {}",
            written.len(),
            changed.join("\n  ")
        ));
    }
    if !gammity_config::diff::restart_required(&before.settings, &after.settings).is_empty() {
        return Some(format!("{name}: a process restart would be needed"));
    }
    None
}

#[test]
fn pinning_changes_nothing_that_runs() {
    let problems: Vec<String> = examples()
        .iter()
        .filter_map(|(name, config)| pin_runtime_change(name, config))
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    let mut c = support::base();
    for i in 0..30 {
        c["streams"].as_array_mut().unwrap().push(json!({
            "id": format!("many-{i}"),
            "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 + i }],
            "outputs": [{ "id": "o", "type": "http_ts" }, { "id": "h", "type": "hls" }],
        }));
    }
    assert_pin_changes_nothing_at_runtime("many streams", &c);
}
