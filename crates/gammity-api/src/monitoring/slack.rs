//! Slack exporter: one message per event, posted to an incoming webhook as `{"text": ...}`,
//! or as the body of the exporter's `template`. Mattermost incoming webhooks and Discord's
//! Slack-compatible endpoint take the same request.
//!
//! The webhook URL is the secret: it never shows up in a log line or an error message.

use std::time::Duration;

use gammity_config::model::SlackExporter;
use gammity_config::model::SlackStyle;
use serde_json::{Value, json};

use super::events::AlertEvent;
use super::http_client;
use super::post::{color, facts, headline, send};
use super::sink::{Context, Delivery, DeliveryError, url_secrets};
use super::template::{Escape, Fields, Template};

/// Delivers events to a Slack incoming webhook.
#[derive(Debug)]
pub(crate) struct Slack {
    client: reqwest::Client,
    url: String,
    template: Option<Template>,
    style: SlackStyle,
    ctx: Context,
}

impl Slack {
    /// The delivery of `cfg`.
    ///
    /// # Errors
    ///
    /// The URL cannot be resolved (an unset environment variable), a bad template, or no
    /// HTTP client.
    pub(super) fn new(cfg: &SlackExporter, ctx: Context) -> Result<Self, String> {
        let url = cfg
            .url
            .resolve()
            .map_err(|e| format!("url: {e}"))?
            .into_owned();
        Self::with_url(url, cfg, ctx)
    }

    fn with_url(url: String, cfg: &SlackExporter, ctx: Context) -> Result<Self, String> {
        let template = cfg
            .template
            .as_deref()
            .map(Template::parse)
            .transpose()
            .map_err(|e| format!("template: {e}"))?;
        Ok(Self {
            client: http_client(Duration::from_secs(u64::from(cfg.timeout_s)))?,
            url,
            template,
            style: cfg.style,
            ctx,
        })
    }

    /// The request bodies of `batch`: one per event, or one for all of them when the events
    /// were grouped and there is no template of the operator's own.
    fn bodies(&self, batch: &[AlertEvent]) -> Vec<String> {
        let fields: Vec<Fields> = batch.iter().map(|e| self.ctx.fields(e)).collect();
        if let Some(t) = &self.template {
            return fields.iter().map(|f| t.render(f, Escape::Json)).collect();
        }
        match self.style {
            SlackStyle::Plain => {
                let text = fields.iter().map(slack_text).collect::<Vec<_>>().join("\n");
                vec![json!({ "text": text }).to_string()]
            }
            SlackStyle::Rich => {
                let attachments: Vec<Value> = batch
                    .iter()
                    .zip(&fields)
                    .take(MAX_ATTACHMENTS)
                    .map(|(e, f)| attachment(e, f))
                    .collect();
                let mut body = json!({ "attachments": attachments });
                if batch.len() > MAX_ATTACHMENTS {
                    body["text"] = json!(format!(
                        "{} more alerts not shown",
                        batch.len() - MAX_ATTACHMENTS
                    ));
                }
                vec![body.to_string()]
            }
        }
    }
}

/// The plain message text: the event line, then one `key: value` line per enrichment field. The
/// values come from a hook, so Slack's control characters are written as entities and a value
/// cannot ping a channel (`<!channel>`) or hide a link.
fn slack_text(fields: &Fields) -> String {
    let mut text = fields.describe();
    for line in fields.extra_lines() {
        text.push('\n');
        text.push_str(&slack_escape(&line));
    }
    text
}

/// Slack shows at most this many attachments per message.
const MAX_ATTACHMENTS: usize = 20;

/// One alert as a Slack attachment: coloured side bar, headline, reason and the facts.
/// Attachments (not blocks) are what Mattermost and Discord's Slack endpoint understand too.
pub(super) fn attachment(event: &AlertEvent, fields: &Fields) -> Value {
    let mut a = json!({
        "fallback": fields.describe(),
        "color": color(event),
        "title": headline(fields),
        "fields": facts(fields)
            .into_iter()
            .map(|(title, value)| json!({ "title": title, "value": value, "short": true }))
            .collect::<Vec<_>>(),
        "footer": format!("gammity {}", fields.version),
        "ts": event.at_ms / 1000,
    });
    if !fields.reason.is_empty() {
        a["text"] = json!(fields.reason);
    }
    if !fields.url.is_empty() {
        a["title_link"] = json!(fields.url);
    }
    if !fields.extra.is_empty() {
        // Enrichment from an alert.enrich hook: one long field per key, escaped like the
        // plain text so a value cannot ping a channel or hide a link.
        if let Some(list) = a["fields"].as_array_mut() {
            for (key, value) in &fields.extra {
                list.push(json!({
                    "title": slack_escape(key),
                    "value": slack_escape(value),
                    "short": false,
                }));
            }
        }
    }
    a
}

/// Slack's control characters written as entities.
fn slack_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

impl Delivery for Slack {
    async fn deliver(&self, batch: &[AlertEvent]) -> Result<(), DeliveryError> {
        let secrets = url_secrets(&self.url);
        for body in self.bodies(batch) {
            let request = self
                .client
                .post(&self.url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
            send(request, &secrets, &[]).await?;
        }
        Ok(())
    }
}
