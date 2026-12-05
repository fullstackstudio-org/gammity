//! PagerDuty exporter (Events API v2). A problem triggers an incident under a dedup key, the
//! event that ends the problem resolves the same key, so PagerDuty shows one incident per
//! problem however often gammity repeats it. The integration key is the secret.

use std::time::Duration;

use gammity_config::model::{AlertSeverity, PagerDutyExporter};
use serde_json::{Value, json};

use super::events::AlertEvent;
use super::http_client;
use super::post::{extra_capped, free_key, json, send};
use super::sink::{Context, Delivery, DeliveryError};
use super::template::{Escape, Fields, Template};

/// The Events API endpoint.
const DEFAULT_URL: &str = "https://events.pagerduty.com/v2/enqueue";
/// Longest summary PagerDuty accepts.
const SUMMARY_MAX: usize = 1024;

/// Longest value of an enrichment field in `custom_details`.
const EXTRA_VALUE_MAX: usize = 1024;

/// Delivers events to PagerDuty.
#[derive(Debug)]
pub(crate) struct PagerDuty {
    client: reqwest::Client,
    url: String,
    key: String,
    template: Option<Template>,
    ctx: Context,
}

impl PagerDuty {
    /// The delivery of `cfg`.
    ///
    /// # Errors
    ///
    /// The key cannot be resolved (an unset environment variable), a bad template, or no
    /// HTTP client.
    pub(super) fn new(cfg: &PagerDutyExporter, ctx: Context) -> Result<Self, String> {
        let key = cfg
            .routing_key
            .resolve()
            .map_err(|e| format!("routing_key: {e}"))?
            .into_owned();
        let template = cfg
            .template
            .as_deref()
            .map(Template::parse)
            .transpose()
            .map_err(|e| format!("template: {e}"))?;
        Ok(Self {
            client: http_client(Duration::from_secs(u64::from(cfg.timeout_s)))?,
            url: cfg
                .api_url
                .clone()
                .unwrap_or_else(|| DEFAULT_URL.to_owned()),
            key,
            template,
            ctx,
        })
    }

    fn summary(&self, fields: &Fields) -> String {
        let text = match &self.template {
            Some(t) => t.render(fields, Escape::None),
            None => fields.describe(),
        };
        clip(&text, SUMMARY_MAX)
    }

    /// What a test does: a change event (it checks the key and never pages anyone) when the
    /// endpoint is PagerDuty's, otherwise an incident that is resolved at once.
    async fn test(&self, event: &AlertEvent) -> Result<(), DeliveryError> {
        let secrets = vec![self.key.clone()];
        let fields = self.ctx.fields(event);
        if let Some(base) = self.url.strip_suffix("/v2/enqueue") {
            let body = json!({
                "routing_key": self.key,
                "payload": {
                    "summary": self.summary(&fields),
                    "source": self.ctx.host().unwrap_or("gammity"),
                    "timestamp": fields.time,
                },
            });
            let request = json(self.client.post(format!("{base}/v2/change/enqueue")), &body);
            send(request, &secrets, &[]).await?;
            return Ok(());
        }
        self.post(
            &trigger(
                &self.key,
                event,
                &fields,
                &self.summary(&fields),
                self.ctx.host(),
            ),
            &secrets,
        )
        .await?;
        self.post(
            &resolve(&self.key, &event.dedup_key(self.ctx.host())),
            &secrets,
        )
        .await
    }

    async fn post(&self, body: &Value, secrets: &[String]) -> Result<(), DeliveryError> {
        let request = json(self.client.post(&self.url), body);
        send(request, secrets, &[]).await.map(|_| ())
    }
}

/// `text` cut to `max` characters.
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

/// The PagerDuty name of a severity.
fn severity(s: AlertSeverity) -> &'static str {
    match s {
        AlertSeverity::Critical => "critical",
        AlertSeverity::Warning => "warning",
        AlertSeverity::Info => "info",
    }
}

/// The request that opens (or updates) the incident of `event`.
pub(super) fn trigger(
    key: &str,
    event: &AlertEvent,
    fields: &Fields,
    summary: &str,
    host: Option<&str>,
) -> Value {
    let mut details = serde_json::Map::new();
    for (name, value) in [
        ("event", &fields.event),
        ("rule", &fields.rule),
        ("stream", &fields.stream),
        ("part", &fields.part),
        ("input", &fields.input),
        ("from", &fields.from),
        ("reason", &fields.reason),
        ("value", &fields.value),
    ] {
        if !value.is_empty() {
            details.insert(name.to_owned(), json!(value));
        }
    }
    // Fields of an `alert.enrich` hook go next to the event's own details, never over them.
    for (key, value) in extra_capped(fields, EXTRA_VALUE_MAX) {
        let key = free_key(&details, &key);
        details.insert(key, json!(value));
    }
    let mut payload = json!({
        "summary": summary,
        "source": host.unwrap_or("gammity"),
        "severity": severity(event.severity()),
        "timestamp": fields.time,
        "class": fields.event,
        "custom_details": details,
    });
    if !fields.stream.is_empty() {
        payload["component"] = json!(fields.stream);
    }
    if !fields.rule.is_empty() {
        payload["group"] = json!(fields.rule);
    }
    let mut body = json!({
        "routing_key": key,
        "event_action": "trigger",
        "dedup_key": event.dedup_key(host),
        "payload": payload,
        "client": "gammity",
    });
    if !fields.url.is_empty() {
        body["links"] = json!([{ "href": fields.url, "text": "Open in gammity" }]);
    }
    body
}

/// The request that resolves the incident under `dedup_key`.
pub(super) fn resolve(key: &str, dedup_key: &str) -> Value {
    json!({ "routing_key": key, "event_action": "resolve", "dedup_key": dedup_key })
}

impl Delivery for PagerDuty {
    async fn deliver(&self, batch: &[AlertEvent]) -> Result<(), DeliveryError> {
        let secrets = vec![self.key.clone()];
        for event in batch {
            if event.test {
                self.test(event).await?;
                continue;
            }
            let body = if event.is_resolution() {
                resolve(&self.key, &event.dedup_key(self.ctx.host()))
            } else {
                let fields = self.ctx.fields(event);
                trigger(
                    &self.key,
                    event,
                    &fields,
                    &self.summary(&fields),
                    self.ctx.host(),
                )
            };
            self.post(&body, &secrets).await?;
        }
        Ok(())
    }
}
