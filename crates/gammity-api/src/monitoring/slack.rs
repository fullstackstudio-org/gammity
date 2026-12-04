//! Slack exporter: one message per event, posted to an incoming webhook as `{"text": ...}`,
//! or as the body of the exporter's `template`. Mattermost incoming webhooks and Discord's
//! Slack-compatible endpoint take the same request.
//!
//! The webhook URL is the secret: it never shows up in a log line or an error message.

use std::time::Duration;

use gammity_config::model::SlackExporter;
use reqwest::StatusCode;
use reqwest::header::RETRY_AFTER;
use serde_json::json;

use super::events::AlertEvent;
use super::http_client;
use super::sink::{Context, Delivery, DeliveryError, mask, url_secrets};
use super::template::{Escape, Fields, Template};

/// Longest piece of the answer of the receiver that goes into an error message.
const ANSWER_MAX: usize = 120;

/// Delivers events to a Slack incoming webhook.
#[derive(Debug)]
pub(crate) struct Slack {
    client: reqwest::Client,
    url: String,
    template: Option<Template>,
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
            ctx,
        })
    }

    /// The request body of `event`.
    fn body(&self, event: &AlertEvent) -> String {
        let fields = self.ctx.fields(event);
        match &self.template {
            Some(t) => t.render(&fields, Escape::Json),
            None => json!({ "text": slack_text(&fields) }).to_string(),
        }
    }
}

/// The message text: the event line, then one `key: value` line per enrichment field. The
/// values come from a hook, so Slack's control characters are written as entities and a value
/// cannot ping a channel (`<!channel>`) or hide a link.
fn slack_text(fields: &Fields) -> String {
    let mut text = fields.describe();
    for line in fields.extra_lines() {
        text.push('\n');
        text.push_str(
            &line
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;"),
        );
    }
    text
}

/// The error of an answer that is not a success.
fn failure(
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
        // A rejected URL or payload will be rejected again.
        DeliveryError::permanent(message)
    };
    match retry_after {
        Some(wait) if status == StatusCode::TOO_MANY_REQUESTS => error.after(wait),
        _ => error,
    }
}

impl Delivery for Slack {
    async fn deliver(&self, batch: &[AlertEvent]) -> Result<(), DeliveryError> {
        for event in batch {
            let result = self
                .client
                .post(&self.url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(self.body(event))
                .send()
                .await;
            let response = match result {
                Ok(r) => r,
                Err(e) => {
                    return Err(DeliveryError::transient(mask(
                        &e.without_url().to_string(),
                        &url_secrets(&self.url),
                    )));
                }
            };
            let status = response.status();
            if status.is_success() {
                continue;
            }
            let retry_after = response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(Duration::from_secs);
            let answer = response.text().await.unwrap_or_default();
            return Err(failure(
                status,
                retry_after,
                &answer,
                &url_secrets(&self.url),
            ));
        }
        Ok(())
    }
}
