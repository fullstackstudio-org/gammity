//! The checked-in JSON schema must match the one generated from the types.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::path::PathBuf;

use gammity_config::{json_schema, json_schema_pretty};
use serde_json::Value;

fn schema_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schema/gammity.schema.json")
}

#[test]
fn checked_in_schema_is_up_to_date() {
    let path = schema_path();
    let on_disk = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let on_disk: Value = serde_json::from_str(&on_disk).expect("schema file is valid JSON");
    assert!(
        on_disk == json_schema(),
        "schema/gammity.schema.json is out of date. Regenerate it with:\n    \
         cargo run -p gammity -- schema > schema/gammity.schema.json"
    );
}

#[test]
fn checked_in_schema_text_is_byte_identical() {
    let on_disk = std::fs::read_to_string(schema_path()).unwrap();
    assert!(
        on_disk == json_schema_pretty(),
        "schema/gammity.schema.json differs from `gammity schema` output. Regenerate it with:\n    \
         cargo run -p gammity -- schema > schema/gammity.schema.json"
    );
}

#[test]
fn schema_is_strict_and_complete() {
    let schema = json_schema();
    assert_eq!(schema["additionalProperties"], false);
    for key in [
        "$schema",
        "version",
        "settings",
        "http",
        "auth",
        "users",
        "api_tokens",
        "logging",
        "epg",
        "streams",
        "adapters",
        "softcam",
        "cas",
        "multiplexes",
        "ui",
        "rtmp",
        "transcoders",
        "transcode_profiles",
    ] {
        assert!(
            schema["properties"].get(key).is_some(),
            "missing top-level key {key}"
        );
    }
    assert!(
        !schema["properties"]
            .as_object()
            .unwrap()
            .contains_key("rtsp")
    );
    assert_eq!(schema["required"], serde_json::json!(["version"]));

    let input_types = type_consts(&schema["$defs"]["Input"]["oneOf"]);
    assert_eq!(
        input_types,
        [
            "udp",
            "http",
            "hls",
            "srt",
            "rtsp",
            "rtmp",
            "file",
            "dvb",
            "capture",
            "image",
            "stream",
            "transcode",
            "gammity"
        ]
    );
    let output_types = type_consts(&schema["$defs"]["Output"]["oneOf"]);
    assert_eq!(
        output_types,
        [
            "udp",
            "http_ts",
            "hls",
            "dash",
            "icecast",
            "srt",
            "preview",
            "rtmp",
            "modulator",
            "http_push",
            "link"
        ]
    );

    // Multiplexes are a real section now, with a typed delivery descriptor.
    let delivery_types = type_consts(&schema["$defs"]["Delivery"]["oneOf"]);
    assert_eq!(delivery_types, ["dvb_c", "dvb_s", "dvb_s2", "dvb_t"]);
    assert_eq!(
        schema["properties"]["multiplexes"]["items"]["$ref"],
        "#/$defs/Multiplex"
    );
    assert!(
        schema["$defs"]["Multiplex"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|k| k == "bitrate_kbps")
    );

    // Every object in the schema rejects unknown keys.
    let mut loose = Vec::new();
    collect_loose_objects(&schema, "#", &mut loose);
    assert!(
        loose.is_empty(),
        "objects without additionalProperties=false: {loose:?}"
    );
}

fn type_consts(one_of: &Value) -> Vec<String> {
    one_of
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            v["properties"]["type"]["const"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

fn collect_loose_objects(value: &Value, path: &str, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            let is_struct = map.get("properties").is_some_and(Value::is_object);
            // `headers` maps are free-form on purpose.
            if is_struct && map.get("additionalProperties") != Some(&Value::Bool(false)) {
                out.push(path.to_owned());
            }
            for (k, v) in map {
                collect_loose_objects(v, &format!("{path}/{k}"), out);
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                collect_loose_objects(v, &format!("{path}/{i}"), out);
            }
        }
        _ => {}
    }
}
