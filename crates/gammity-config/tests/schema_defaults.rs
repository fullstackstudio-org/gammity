//! A setting whose description names a literal default must carry it as the machine-readable
//! `default` of the JSON schema, so the dashboard can show it as a placeholder and a hint and
//! write it when an entry is pinned (task 18.7).
//!
//! A description claims a literal default with `Default: 7`, `(default 5)`, ``Default: `drop` ``,
//! `Default: true` or, for a flag, `Off by default`. Defaults that are computed ("Default: the
//! position in the list", "Default: none", "Default: unlimited") are not literals and need
//! nothing. The few literals that cannot be a schema default are listed in [`EXEMPT`], each with
//! the reason.

#![allow(clippy::unwrap_used)]

use gammity_config::json_schema;
use serde_json::Value;

/// `(owner.field, reason)`: a description with a literal default that is deliberately not the
/// schema `default`.
const EXEMPT: &[(&str, &str)] = &[
    (
        "DvrSettings.export_tmp_dir",
        "computed: `tmp` inside `settings.data_dir`",
    ),
    (
        "Output.stage",
        "depends on whether the stream is placed (`ingest` when it is not)",
    ),
    (
        "Output.standby",
        "depends on the output type (`active_only` for push outputs)",
    ),
    (
        "Output.oheadbw",
        "libsrt's own default, and the field cannot be set together with `maxbw_kbps`",
    ),
    (
        "Output.path",
        "a template over the stream id (`/hls/{id}`), computed per stream",
    ),
    (
        "AudioProfile.bitrate_kbps",
        "128 per stereo track, a codec default otherwise",
    ),
    ("Exporter.port", "depends on the TLS mode (587, 465 or 25)"),
    ("Link.id", "the cluster id, else a generated instance id"),
    ("Stream.tvg_id", "the EPG channel id, else the stream id"),
    (
        "DvrProgrammeFiles.dir",
        "a directory inside settings.data_dir",
    ),
    ("StreamDvr.epg_padding_after_s", "follows `epg_padding_s`"),
    ("StreamQuality.audio", "follows `settings.quality.audio`"),
    (
        "StreamQuality.enabled",
        "follows `settings.quality.enabled`",
    ),
    ("StreamQuality.video", "follows `settings.quality.video`"),
    (
        "ServiceInfo.provider",
        "follows `settings.service.provider`, else the input's provider",
    ),
    (
        "User.must_change_password",
        "the text names the `admin` account, not a default value",
    ),
    (
        "DvrSettings.dir",
        "a directory inside `settings.data_dir`, computed from it",
    ),
    (
        "TransportRule.latency_ms",
        "falls back to `cluster.srt_latency_ms`, else what the providing node offers",
    ),
    (
        "VideoEncode.rc",
        "depends on which of `bitrate_kbps` and `crf` is set",
    ),
    (
        "Burn.offset",
        "an object (0, 0) that the editor shows as two numbers",
    ),
    (
        "Logo.offset",
        "an object (0, 0) that the editor shows as two numbers",
    ),
];

/// The literal a description claims as the default of the field, when it claims one.
fn claimed_default(description: &str, boolean: bool) -> Option<String> {
    // Doc comments wrap lines anywhere: "Off by\ndefault".
    let description = description.split_whitespace().collect::<Vec<_>>().join(" ");
    let description = description.as_str();
    let lower = description.to_lowercase();
    if boolean && (lower.contains("off by default") || lower.contains("default: off")) {
        return Some("false".to_owned());
    }
    let mut from = 0;
    while let Some(at) = lower[from..].find("default") {
        let start = from + at + "default".len();
        from = start;
        // The text after the word, minus `:`, `is` and spaces.
        let mut rest = description[start..].trim_start_matches([':', ' ']);
        if let Some(r) = rest.strip_prefix("is ") {
            rest = r;
        }
        let token: String = if let Some(r) = rest.strip_prefix('`') {
            r.split('`').next().unwrap_or("").to_owned()
        } else {
            let t: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
                .collect();
            let t = t.trim_end_matches('.').to_owned();
            let is_number = t.parse::<f64>().is_ok();
            if is_number || t == "true" || t == "false" {
                t
            } else {
                String::new()
            }
        };
        if !token.is_empty() {
            return Some(token);
        }
    }
    None
}

fn walk(node: &Value, owner: &str, out: &mut Vec<String>) {
    let Some(obj) = node.as_object() else { return };
    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        for (key, prop) in props {
            let description = prop
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            let is_bool = type_is(prop, "boolean");
            if prop.get("default").is_none()
                && let Some(claim) = claimed_default(description, is_bool)
                && !EXEMPT.iter().any(|(p, _)| *p == format!("{owner}.{key}"))
            {
                out.push(format!(
                    "{owner}.{key}: says default `{claim}`: {description}"
                ));
            }
            walk(prop, owner, out);
        }
    }
    for key in ["oneOf", "anyOf", "allOf"] {
        if let Some(list) = obj.get(key).and_then(Value::as_array) {
            for v in list {
                walk(v, owner, out);
            }
        }
    }
    if let Some(items) = obj.get("items") {
        walk(items, owner, out);
    }
    if let Some(extra) = obj.get("additionalProperties") {
        walk(extra, owner, out);
    }
}

fn type_is(node: &Value, want: &str) -> bool {
    match node.get("type") {
        Some(Value::String(t)) => t == want,
        Some(Value::Array(l)) => l.iter().any(|t| t == want),
        _ => false,
    }
}

#[test]
fn described_defaults_are_in_the_schema() {
    let schema = json_schema();
    let mut missing = Vec::new();
    if let Some(defs) = schema.get("$defs").and_then(Value::as_object) {
        for (name, def) in defs {
            walk(def, name, &mut missing);
        }
    }
    walk(&schema, "Config", &mut missing);
    missing.sort();
    missing.dedup();
    assert!(
        missing.is_empty(),
        "{} setting(s) name a default in the description but have no schema `default` \
         (add `#[schemars(extend(\"default\" = ...))]`, or exempt it with a reason):\n{}",
        missing.len(),
        missing.join("\n")
    );
}

#[test]
fn exemptions_still_exist() {
    let text = serde_json::to_string(&json_schema()).unwrap();
    for (path, _) in EXEMPT {
        let (_, field) = path.split_once('.').unwrap();
        assert!(
            text.contains(&format!("\"{field}\"")),
            "exemption {path} names a field that no longer exists"
        );
    }
}

/// The schema node of a dotted path (`settings.update.api`), following `$ref` and `anyOf`.
fn node_at<'a>(schema: &'a Value, path: &str) -> Option<&'a Value> {
    let mut node = schema;
    for key in path.split('.') {
        let key = key.trim_end_matches("[]");
        node = resolve(schema, node);
        node = node.get("properties")?.get(key)?;
        if let Some(items) = node.get("items") {
            node = items;
        }
    }
    Some(node)
}

fn resolve<'a>(schema: &'a Value, node: &'a Value) -> &'a Value {
    if let Some(r) = node.get("$ref").and_then(Value::as_str) {
        let name = r.trim_start_matches("#/$defs/");
        return resolve(schema, &schema["$defs"][name]);
    }
    if let Some(list) = node.get("anyOf").and_then(Value::as_array)
        && let Some(inner) = list
            .iter()
            .find(|n| n.get("type") != Some(&Value::String("null".into())))
    {
        return resolve(schema, inner);
    }
    node
}

/// Every line of the changed-defaults table names a real setting, whose schema default is the new
/// one, so the table cannot drift away from the model.
#[test]
fn changed_defaults_table_matches_the_schema() {
    let schema = json_schema();
    for c in gammity_config::changed_defaults::CHANGED_DEFAULTS {
        let node =
            node_at(&schema, c.path).unwrap_or_else(|| panic!("{}: no such setting", c.path));
        assert_ne!(c.from, c.to, "{}: from and to are the same", c.path);
        let default = node
            .get("default")
            .unwrap_or_else(|| panic!("{}: the schema has no default", c.path));
        assert_eq!(
            default.to_string(),
            c.to,
            "{}: the schema default is not `to`",
            c.path
        );
    }
}
