//! The plumbing the HTTP alert exporters share: sending a request, and turning an answer that
//! is not a success into a [`DeliveryError`] that says whether trying again can help and
//! never contains the secret in the URL or the credentials.

use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::RETRY_AFTER;

use super::events::AlertEvent;
use super::sink::{DeliveryError, mask};
use super::template::Fields;

/// Longest piece of the answer of the receiver that goes into an error message.
pub(super) const ANSWER_MAX: usize = 120;

/// The error of an answer that is not a success.
pub(super) fn failure(
    status: StatusCode,
    retry_after: Option<Duration>,
    answer: &str,
    secrets: &[String],
) -> DeliveryError {
    let answer: String = answer.trim().chars().take(ANSWER_MAX).collect();
    let message = if answer.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {}", mask(&answer, secrets))
    };
    let transient = status == StatusCode::TOO_MANY_REQUESTS
        || status == StatusCode::REQUEST_TIMEOUT
        || status.is_server_error();
    let error = if transient {
        DeliveryError::transient(message)
    } else {
        // A rejected URL, key or payload will be rejected again.
        DeliveryError::permanent(message)
    };
    match retry_after {
        Some(wait) if status == StatusCode::TOO_MANY_REQUESTS => error.after(wait),
        _ => error,
    }
}

/// Sends `request`. A success (or one of the `also_ok` statuses) gives the status and the
/// answer; any other answer or a failure to connect is a [`DeliveryError`] in which every
/// string of `secrets` is masked.
pub(super) async fn send(
    request: reqwest::RequestBuilder,
    secrets: &[String],
    also_ok: &[StatusCode],
) -> Result<(StatusCode, String), DeliveryError> {
    let response = match request.send().await {
        Ok(r) => r,
        Err(e) => {
            return Err(DeliveryError::transient(mask(
                &e.without_url().to_string(),
                secrets,
            )));
        }
    };
    let status = response.status();
    let retry_after = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs);
    let answer = response.text().await.unwrap_or_default();
    if status.is_success() || also_ok.contains(&status) {
        return Ok((status, answer));
    }
    Err(failure(status, retry_after, &answer, secrets))
}

/// The colour of an alert in a chat message: red for critical, amber for a warning, blue for
/// news, green for an alert that ended.
pub(super) fn color(event: &AlertEvent) -> &'static str {
    use gammity_config::model::AlertSeverity as S;
    if event.is_resolution() {
        return "#188038";
    }
    match event.severity() {
        S::Critical => "#d93025",
        S::Warning => "#f29900",
        S::Info => "#1a73e8",
    }
}

/// A headline for an alert: the event, or for a rule the rule and whether it fires.
pub(super) fn headline(fields: &Fields) -> String {
    match (fields.event.as_str(), fields.rule.is_empty()) {
        ("test", _) => "gammity test message".to_owned(),
        ("rule_firing", false) => format!("Firing: {}", fields.rule_label()),
        ("rule_resolved", false) => format!("Resolved: {}", fields.rule_label()),
        _ if fields.stream.is_empty() => fields.event.clone(),
        _ => format!("{}: {}", fields.stream_label(), fields.event),
    }
}

/// The facts of an alert as name and value pairs, empty values left out.
pub(super) fn facts(fields: &Fields) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let mut add = |name: &'static str, value: String| {
        if !value.is_empty() {
            out.push((name, value));
        }
    };
    if !fields.rule.is_empty() {
        add("Stream", fields.stream_label());
    }
    add("Severity", fields.severity.clone());
    add("Input", fields.input.clone());
    add("From", fields.from.clone());
    add("Part", fields.part.clone());
    add("Value", fields.value.clone());
    add("Host", fields.host.clone());
    add("Time", fields.time.clone());
    out
}

/// `request` with `body` as its JSON body.
pub(super) fn json(
    request: reqwest::RequestBuilder,
    body: &serde_json::Value,
) -> reqwest::RequestBuilder {
    request
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
}

/// The fields an `alert.enrich` hook added, in key order, each value cut to `max` characters
/// (with an ellipsis). The hook output was already cleaned of control characters and capped
/// when it was accepted; this is the cap of the receiver: Teams cards and Opsgenie details
/// are smaller than what a hook may answer.
pub(super) fn extra_capped(fields: &Fields, max: usize) -> Vec<(String, String)> {
    fields
        .extra
        .iter()
        .map(|(k, v)| {
            let value = if v.chars().count() <= max {
                v.clone()
            } else {
                let mut cut: String = v.chars().take(max.saturating_sub(1)).collect();
                cut.push('\u{2026}');
                cut
            };
            (k.clone(), value)
        })
        .collect()
}

/// The name under which an enrichment field goes into a map that holds gammity's own
/// details: its own key, or `extra_<key>` when the key is already taken (a hook cannot
/// overwrite `stream` or `severity` of the incident).
pub(super) fn free_key(map: &serde_json::Map<String, serde_json::Value>, key: &str) -> String {
    if map.contains_key(key) {
        format!("extra_{key}")
    } else {
        key.to_owned()
    }
}
