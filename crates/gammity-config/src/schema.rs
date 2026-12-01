//! The JSON schema of the config file, generated from the model types.

use crate::model::Config;

/// Path of the checked-in schema, relative to the repository root.
pub const SCHEMA_FILE: &str = "schema/gammity.schema.json";

/// The JSON schema as a value.
#[must_use]
pub fn json_schema() -> serde_json::Value {
    let mut value = serde_json::to_value(schemars::schema_for!(Config)).unwrap_or_default();
    if let Some(obj) = value.as_object_mut() {
        obj.insert("title".to_owned(), "gammity configuration".into());
    }
    // Keys in a fixed order, however the generator built the objects.
    crate::document::sort_keys(&mut value);
    value
}

/// The JSON schema as pretty-printed text with a trailing newline; this is exactly the content
/// of `schema/gammity.schema.json` (`gammity schema > schema/gammity.schema.json`).
#[must_use]
pub fn json_schema_pretty() -> String {
    let mut text = serde_json::to_string_pretty(&json_schema()).unwrap_or_default();
    text.push('\n');
    text
}
