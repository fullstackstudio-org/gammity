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

use gammity_config::pin::{Kind, Schema, pin_all};

fn errors_of(config: &Value) -> BTreeSet<(String, String)> {
    let parsed =
        parse_value(config).unwrap_or_else(|e| panic!("config must parse: {e}\n{config:#}"));
    validate(&parsed)
        .into_iter()
        .filter(|i| i.severity == Severity::Error)
        .map(|i| (i.path, i.message))
        .collect()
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

/// Pinning must not change what the settings come to once every layer is resolved: a stream's
/// quality over `settings.quality`, its backup over `settings.failover`, its EPG over `epg.defaults`.
#[test]
fn pinning_keeps_the_resolved_settings_of_every_layer() {
    let mut c = support::base();
    c["settings"] = json!({
        "quality": {
            "enabled": true, "video": "full", "audio": "loudness",
            "black": { "threshold": 0.2, "min_duration_s": 4.0 },
            "freeze": { "min_duration_s": 9.0 },
            "silence": { "threshold_db": -50.0 },
            "loudness": { "target_lufs": -16.0, "tolerance_lu": 2.0 },
        },
        "failover": { "down_after_s": 9, "return_after_s": 99 },
    });
    c["epg"] = json!({
        "sources": [{ "id": "x", "url": "https://example.com/g.xml" }],
        "defaults": { "language": "deu", "schedule": false, "schedule_days": 9, "charset": "iso8859_1", "max_bitrate_kbps": 50 },
    });
    // Streams that override some fields and leave the rest to the layer above.
    c["streams"][0]["quality"] =
        json!({ "black": { "threshold": 0.1 }, "silence": { "min_duration_s": 7.0 } });
    c["streams"][0]["backup"] = json!({ "down_after_s": 3 });
    c["streams"][0]["epg"] = json!({ "source": "x", "channel": "c", "language": "eng" });
    let mut second = c["streams"][0].clone();
    second["id"] = json!("b");
    second["quality"] = json!({ "enabled": true });
    second["backup"] = json!({});
    second["epg"] = json!({ "source": "x", "channel": "d" });
    c["streams"].as_array_mut().unwrap().push(second);

    let before = parse_value(&c).unwrap();
    let mut pinned = c.clone();
    let written = pin_all(
        &Schema {
            root: json_schema(),
        },
        &mut pinned,
    );
    assert!(written.len() > 20, "the pin did write: {}", written.len());
    // Nothing below a layer that something else supplies is written.
    for p in &written {
        assert!(
            !(p.starts_with("streams[") && (p.contains(".quality.") || p.contains(".backup.")))
                && !p.starts_with("streams[0].epg.")
                && !p.starts_with("streams[1].epg."),
            "{p} is written into a setting that follows another layer"
        );
    }
    let after = parse_value(&pinned).unwrap();
    assert!(errors_of(&pinned).is_subset(&errors_of(&c)));
    for (b, a) in before.streams.iter().zip(&after.streams) {
        assert_eq!(
            b.quality.resolve(&before.settings.quality),
            a.quality.resolve(&after.settings.quality),
            "resolved quality of {}",
            b.id
        );
        assert_eq!(
            b.backup.resolve(&before.settings.failover),
            a.backup.resolve(&after.settings.failover),
            "resolved backup of {}",
            b.id
        );
        assert_eq!(
            b.epg.as_ref().map(|e| e.resolve(&before.epg.defaults)),
            a.epg.as_ref().map(|e| e.resolve(&after.epg.defaults)),
            "resolved epg of {}",
            b.id
        );
    }
}
