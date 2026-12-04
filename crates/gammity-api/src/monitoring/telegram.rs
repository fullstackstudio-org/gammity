//! Telegram exporter: one message per event from a bot, through the Bot API's `sendMessage`.
//!
//! The bot token is part of the request URL, so it is masked in every error message and never
//! logged. A `429` answer carries the number of seconds to wait (`parameters.retry_after`);
//! the sink waits that long instead of its own backoff. The other `4xx` answers (a wrong
//! token, a chat the bot is not in) are not retried.

use std::time::Duration;

use gammity_config::model::TelegramExporter;
use reqwest::StatusCode;
use serde_json::{Value, json};

use super::events::AlertEvent;
use super::http_client;
use super::sink::{Context, Delivery, DeliveryError, mask};
use super::template::{Escape, Template};

/// The Bot API.
pub(super) const API_BASE: &str = "https://api.telegram.org";
/// Longest message Telegram accepts, in characters.
const TEXT_MAX: usize = 4096;
/// Longest piece of an error description that goes into a message.
const DESCRIPTION_MAX: usize = 200;

/// Delivers events as Telegram messages.
#[derive(Debug)]
pub(crate) struct Telegram {
    client: reqwest::Client,
    /// `<base>/bot<token>/sendMessage`.
    url: String,
    token: String,
    chat_id: Value,
    template: Option<Template>,
    ctx: Context,
}

/// `chat_id` as the Bot API wants it: a number for numeric ids, a string for `@channel`.
fn chat_id_value(chat_id: &str) -> Value {
    chat_id
        .parse::<i64>()
        .map_or_else(|_| json!(chat_id), |n| json!(n))
}

/// The text cut to what Telegram accepts, ending in `…` when something was left out.
fn clip(text: &str) -> String {
    if text.chars().count() <= TEXT_MAX {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(TEXT_MAX - 1).collect();
    out.push('\u{2026}');
    out
}

impl Telegram {
    /// The delivery of `cfg`, talking to the real Bot API.
    ///
    /// # Errors
    ///
    /// The token cannot be resolved (an unset environment variable), a bad template, or no
    /// HTTP client.
    pub(super) fn new(cfg: &TelegramExporter, ctx: Context) -> Result<Self, String> {
        Self::with_base(cfg, ctx, API_BASE)
    }

    /// The delivery of `cfg`, talking to a Bot API at `base` (tests use a local server).
    pub(super) fn with_base(
        cfg: &TelegramExporter,
        ctx: Context,
        base: &str,
    ) -> Result<Self, String> {
        let token = cfg
            .bot_token
            .resolve()
            .map_err(|e| format!("bot_token: {e}"))?
            .into_owned();
        let template = cfg
            .template
            .as_deref()
            .map(Template::parse)
            .transpose()
            .map_err(|e| format!("template: {e}"))?;
        Ok(Self {
            client: http_client(Duration::from_secs(u64::from(cfg.timeout_s)))?,
            url: format!("{}/bot{token}/sendMessage", base.trim_end_matches('/')),
            token,
            chat_id: chat_id_value(&cfg.chat_id),
            template,
            ctx,
        })
    }

    /// The request bodies of `batch`: one per event, or one for all of them when the events
    /// were grouped and there is no template of the operator's own.
    fn bodies(&self, batch: &[AlertEvent]) -> Vec<String> {
        let texts: Vec<String> = match &self.template {
            Some(t) => batch
                .iter()
                .map(|e| t.render(&self.ctx.fields(e), Escape::None))
                .collect(),
            None => {
                let lines: Vec<String> = batch
                    .iter()
                    .map(|e| self.ctx.fields(e).describe_with_extra())
                    .collect();
                vec![lines.join("\n")]
            }
        };
        texts
            .iter()
            .map(|text| {
                json!({
                    "chat_id": self.chat_id,
                    "text": clip(text),
                    "disable_web_page_preview": true,
                })
                .to_string()
            })
            .collect()
    }

    /// What must not show up in a message: the token, its secret half and the request URL.
    fn secrets(&self) -> Vec<String> {
        let mut out = vec![self.token.clone(), self.url.clone()];
        if let Some((_, secret)) = self.token.split_once(':') {
            out.push(secret.to_owned());
        }
        out
    }

    /// The error of an answer that is not a success.
    fn failure(&self, status: StatusCode, answer: &str) -> DeliveryError {
        let parsed: Value = serde_json::from_str(answer).unwrap_or(Value::Null);
        let description: String = parsed["description"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(DESCRIPTION_MAX)
            .collect();
        let message = if description.is_empty() {
            format!("HTTP {status}")
        } else {
            format!("HTTP {status}: {}", mask(&description, &self.secrets()))
        };
        let retry_after = parsed["parameters"]["retry_after"].as_u64();
        if status == StatusCode::TOO_MANY_REQUESTS || retry_after.is_some() {
            let wait = Duration::from_secs(retry_after.unwrap_or(1));
            return DeliveryError::transient(message).after(wait);
        }
        if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT {
            DeliveryError::transient(message)
        } else {
            DeliveryError::permanent(message)
        }
    }
}

impl Delivery for Telegram {
    async fn deliver(&self, batch: &[AlertEvent]) -> Result<(), DeliveryError> {
        for body in self.bodies(batch) {
            let result = self
                .client
                .post(&self.url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body)
                .send()
                .await;
            let response = match result {
                Ok(r) => r,
                Err(e) => {
                    return Err(DeliveryError::transient(mask(
                        &e.without_url().to_string(),
                        &self.secrets(),
                    )));
                }
            };
            let status = response.status();
            let answer = response.text().await.unwrap_or_default();
            if status.is_success() {
                // `ok: false` with a 200 does not happen, but the flag is the contract.
                if serde_json::from_str::<Value>(&answer)
                    .is_ok_and(|v| v["ok"] == Value::Bool(false))
                {
                    return Err(self.failure(StatusCode::BAD_REQUEST, &answer));
                }
                continue;
            }
            return Err(self.failure(status, &answer));
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn numeric_chat_ids_are_numbers() {
        assert_eq!(chat_id_value("-100123"), json!(-100_123));
        assert_eq!(chat_id_value("@alerts_channel"), json!("@alerts_channel"));
    }

    #[test]
    fn long_text_is_clipped() {
        let long = "x".repeat(5000);
        let clipped = clip(&long);
        assert_eq!(clipped.chars().count(), TEXT_MAX);
        assert!(clipped.ends_with('\u{2026}'));
        assert_eq!(clip("short"), "short");
    }
}
