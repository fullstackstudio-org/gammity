//! Opsgenie exporter (Alert API v2). A problem creates an alert with the dedup key as its
//! alias (Opsgenie counts a repeat instead of creating a second alert), the event that ends
//! the problem closes the alert with that alias. The API key is the secret.

use std::time::Duration;

use gammity_config::model::{AlertSeverity, OpsgenieExporter};
use reqwest::StatusCode;
use serde_json::{Value, json};

use super::events::AlertEvent;
use super::http_client;
use super::pct;
use super::post::{extra_capped, free_key, json, send};
use super::sink::{Context, Delivery, DeliveryError};
use super::template::{Escape, Fields, Template};

/// Longest message Opsgenie accepts.
const MESSAGE_MAX: usize = 130;
/// Longest alias Opsgenie accepts.
const ALIAS_MAX: usize = 512;

/// Longest value of a `details` entry Opsgenie accepts.
const EXTRA_VALUE_MAX: usize = 512;

/// Delivers events to Opsgenie.
#[derive(Debug)]
pub(crate) struct Opsgenie {
    client: reqwest::Client,
    base: String,
    key: String,
    team: Option<String>,
    template: Option<Template>,
    ctx: Context,
}

impl Opsgenie {
    /// The delivery of `cfg`.
    ///
    /// # Errors
    ///
    /// The key cannot be resolved (an unset environment variable), a bad template, or no
    /// HTTP client.
    pub(super) fn new(cfg: &OpsgenieExporter, ctx: Context) -> Result<Self, String> {
        let key = cfg
            .api_key
            .resolve()
            .map_err(|e| format!("api_key: {e}"))?
            .into_owned();
        let template = cfg
            .template
            .as_deref()
            .map(Template::parse)
            .transpose()
            .map_err(|e| format!("template: {e}"))?;
        let base = cfg
            .api_url
            .as_deref()
            .unwrap_or_else(|| cfg.region.base_url())
            .trim_end_matches('/')
            .to_owned();
        Ok(Self {
            client: http_client(Duration::from_secs(u64::from(cfg.timeout_s)))?,
            base,
            key,
            team: cfg.team.clone(),
            template,
            ctx,
        })
    }

    fn message(&self, fields: &Fields) -> String {
        let text = match &self.template {
            Some(t) => t.render(fields, Escape::None),
            None => fields.describe(),
        };
        clip(&text, MESSAGE_MAX)
    }

    fn authorization(&self) -> String {
        format!("GenieKey {}", self.key)
    }

    /// A test checks the key against the account and creates nothing: Opsgenie has no
    /// dry run, and an alert that is closed at once still notifies the on-call person.
    async fn test(&self) -> Result<(), DeliveryError> {
        let request = self
            .client
            .get(format!("{}/v2/account", self.base))
            .header(reqwest::header::AUTHORIZATION, self.authorization());
        send(request, std::slice::from_ref(&self.key), &[])
            .await
            .map(|_| ())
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

/// P1 for critical, P3 for a warning, P5 for news.
fn priority(s: AlertSeverity) -> &'static str {
    match s {
        AlertSeverity::Critical => "P1",
        AlertSeverity::Warning => "P3",
        AlertSeverity::Info => "P5",
    }
}

/// The request body that creates the alert of `event`.
pub(super) fn create(
    event: &AlertEvent,
    fields: &Fields,
    message: &str,
    alias: &str,
    team: Option<&str>,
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
        ("value", &fields.value),
        ("link", &fields.url),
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
    let mut body = json!({
        "message": message,
        "alias": alias.chars().take(ALIAS_MAX).collect::<String>(),
        "description": fields.describe(),
        "source": host.unwrap_or("gammity"),
        "priority": priority(event.severity()),
        "tags": ["gammity", fields.event, fields.severity],
        "details": details,
    });
    if !fields.stream.is_empty() {
        body["entity"] = json!(fields.stream);
    }
    if let Some(team) = team {
        body["responders"] = json!([{ "type": "team", "name": team }]);
    }
    body
}

/// The request body that closes an alert.
pub(super) fn close(fields: &Fields, host: Option<&str>) -> Value {
    json!({
        "source": host.unwrap_or("gammity"),
        "note": if fields.reason.is_empty() { fields.describe() } else { fields.reason.clone() },
    })
}

impl Delivery for Opsgenie {
    async fn deliver(&self, batch: &[AlertEvent]) -> Result<(), DeliveryError> {
        let secrets = vec![self.key.clone()];
        for event in batch {
            if event.test {
                self.test().await?;
                continue;
            }
            let fields = self.ctx.fields(event);
            let alias = event.dedup_key(self.ctx.host());
            let request = if event.is_resolution() {
                json(
                    self.client.post(format!(
                        "{}/v2/alerts/{}/close?identifierType=alias",
                        self.base,
                        pct(&alias)
                    )),
                    &close(&fields, self.ctx.host()),
                )
            } else {
                json(
                    self.client.post(format!("{}/v2/alerts", self.base)),
                    &create(
                        event,
                        &fields,
                        &self.message(&fields),
                        &alias,
                        self.team.as_deref(),
                        self.ctx.host(),
                    ),
                )
            };
            let request = request.header(reqwest::header::AUTHORIZATION, self.authorization());
            // An alert that is gone already (closed by hand) is as good as closed.
            let also_ok: &[StatusCode] = if event.is_resolution() {
                &[StatusCode::NOT_FOUND]
            } else {
                &[]
            };
            send(request, &secrets, also_ok).await?;
        }
        Ok(())
    }
}
