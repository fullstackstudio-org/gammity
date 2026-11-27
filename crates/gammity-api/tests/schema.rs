//! The checked-in schema of the API types must match the code; the UI types are generated
//! from it.

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

#[test]
fn checked_in_api_schema_is_up_to_date() {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schema/gammity-api.schema.json");
    let on_disk = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    assert!(
        on_disk == gammity_api::dto::api_schema_pretty(),
        "schema/gammity-api.schema.json is out of date. Regenerate it and the UI types with:\n    \
         scripts/gen-ui-types.sh"
    );
}

#[test]
fn schema_names_the_messages_and_the_rows() {
    let schema = gammity_api::dto::api_schema();
    let defs = schema["$defs"].as_object().unwrap();
    for name in [
        "StreamRow",
        "StreamStatus",
        "ServerMessage",
        "ClientMessage",
        "SystemStats",
        "LogLine",
        "ConfigView",
        "SessionInfo",
    ] {
        assert!(defs.contains_key(name), "missing {name}");
    }
}
