//! Helpers shared by the integration tests.

#![allow(dead_code, clippy::unwrap_used)]

use gammity_config::{Issue, Severity, parse_value, validate};
use serde_json::{Value, json};

/// A small valid config with one stream; tests mutate it to break one rule at a time.
pub fn base() -> Value {
    json!({
        "version": 1,
        "http": { "listeners": [{ "bind": "127.0.0.1:8000" }] },
        "streams": [{
            "id": "a",
            "inputs": [{ "id": "i", "type": "udp", "address": "239.1.1.1", "port": 5000 }],
            "outputs": [{ "id": "o", "type": "http_ts" }]
        }]
    })
}

/// Parse (must succeed) and validate.
pub fn issues(config: &Value) -> Vec<Issue> {
    let parsed = parse_value(config).unwrap_or_else(|e| panic!("config must parse: {e}"));
    validate(&parsed)
}

pub fn errors(config: &Value) -> Vec<Issue> {
    issues(config)
        .into_iter()
        .filter(|i| i.severity == Severity::Error)
        .collect()
}

pub fn warnings(config: &Value) -> Vec<Issue> {
    issues(config)
        .into_iter()
        .filter(|i| i.severity == Severity::Warning)
        .collect()
}

/// Assert there is an error at exactly `path` whose message contains `needle`.
#[track_caller]
pub fn assert_error(config: &Value, path: &str, needle: &str) {
    let found = errors(config);
    assert!(
        found
            .iter()
            .any(|i| i.path == path && i.message.contains(needle)),
        "expected an error at {path} containing {needle:?}, got:\n{}",
        render(&found)
    );
}

/// Assert there is a warning at exactly `path` whose message contains `needle`.
#[track_caller]
pub fn assert_warning(config: &Value, path: &str, needle: &str) {
    let found = warnings(config);
    assert!(
        found
            .iter()
            .any(|i| i.path == path && i.message.contains(needle)),
        "expected a warning at {path} containing {needle:?}, got:\n{}",
        render(&found)
    );
}

#[track_caller]
pub fn assert_valid(config: &Value) {
    let found = errors(config);
    assert!(
        found.is_empty(),
        "expected no errors, got:\n{}",
        render(&found)
    );
}

pub fn render(issues: &[Issue]) -> String {
    issues
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}
