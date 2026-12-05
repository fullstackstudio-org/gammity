//! Monitoring types of the API: the state of the exporters and the result of a test
//! message. Secrets and the receivers' addresses never appear here.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Answer of `GET /monitoring`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MonitoringStatus {
    /// The exporters of the config, in file order.
    pub exporters: Vec<ExporterStatus>,
    /// The alert rules of the config, in file order.
    #[serde(default)]
    pub rules: Vec<RuleStatus>,
}

/// One alert rule of `monitoring.rules` and what it has found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RuleStatus {
    /// Rule id.
    pub id: String,
    /// Whether the config enables it.
    pub enabled: bool,
    /// The subjects (streams, adapters; empty text for the server) the alert is raised for.
    pub firing: Vec<RuleFiring>,
}

/// One raised alert of a rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RuleFiring {
    /// The stream or adapter, empty for a rule about the server.
    pub subject: String,
    /// Since when the alert is raised, Unix milliseconds.
    pub since_ms: u64,
    /// What is wrong, in words.
    pub reason: String,
}

/// One exporter of `monitoring.exporters`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExporterStatus {
    /// Exporter id.
    pub id: String,
    /// The `type` of the exporter.
    #[serde(rename = "type")]
    pub kind: String,
    /// Whether the config enables it.
    pub enabled: bool,
    /// Whether it runs (an enabled exporter that cannot start does not).
    pub running: bool,
    /// Why an enabled exporter does not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Delivery counters; only the exporters that send events have them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<ExporterDelivery>,
}

/// What an alert exporter delivered since it started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExporterDelivery {
    /// Events waiting for delivery.
    pub queued: u64,
    /// Events delivered.
    pub sent: u64,
    /// Events given up on after their retries.
    pub failed: u64,
    /// Events dropped because the queue was full.
    pub dropped: u64,
    /// Events left out by `cooldown_s`.
    pub suppressed: u64,
    /// Events that got fields from the `alert_enrich` hook of the exporter (`enrich`).
    #[serde(default)]
    pub enriched: u64,
    /// Events the `alert_enrich` hook dropped (only with `may_suppress`). Not counted in
    /// `suppressed`, which is the cooldown.
    #[serde(default)]
    pub enrich_suppressed: u64,
    /// Events whose enrichment failed or gave an unusable answer: they were sent unchanged.
    #[serde(default)]
    pub enrich_failed: u64,
    /// When the last delivery worked, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success: Option<String>,
    /// The last failed attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<ExporterError>,
}

/// A failed delivery attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExporterError {
    /// When, RFC 3339.
    pub at: String,
    /// What went wrong.
    pub message: String,
}

/// Answer of `POST /monitoring/exporters/{id}/test`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExporterTestResult {
    /// The receiver accepted the test message.
    pub ok: bool,
    /// Why it did not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// How long the attempt took, in milliseconds.
    pub duration_ms: u64,
}
