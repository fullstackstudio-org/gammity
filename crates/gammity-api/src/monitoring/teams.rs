//! Microsoft Teams exporter: an Adaptive Card per event (or one card for a group of events),
//! posted to a channel's incoming webhook or a Workflows "When a Teams webhook request is
//! received" URL. The URL is the secret: it never shows up in a log line or an error.

use std::time::Duration;

use gammity_config::model::TeamsExporter;
use serde_json::{Value, json};

use super::events::AlertEvent;
use super::http_client;
use super::post::{extra_capped, facts, headline, send};
use super::sink::{Context, Delivery, DeliveryError, url_secrets};
use super::template::{Escape, Fields, Template};

/// Delivers events to a Teams webhook.
#[derive(Debug)]
pub(crate) struct Teams {
    client: reqwest::Client,
    url: String,
    template: Option<Template>,
    ctx: Context,
}

impl Teams {
    /// The delivery of `cfg`.
    ///
    /// # Errors
    ///
    /// The URL cannot be resolved (an unset environment variable), a bad template, or no
    /// HTTP client.
    pub(super) fn new(cfg: &TeamsExporter, ctx: Context) -> Result<Self, String> {
        let url = cfg
            .url
            .resolve()
            .map_err(|e| format!("url: {e}"))?
            .into_owned();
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

    /// The request bodies of `batch`: one per event, or one card for all of them when the
    /// events were grouped and the operator has no template of their own.
    fn bodies(&self, batch: &[AlertEvent]) -> Vec<String> {
        let fields: Vec<Fields> = batch.iter().map(|e| self.ctx.fields(e)).collect();
        if let Some(t) = &self.template {
            return fields.iter().map(|f| t.render(f, Escape::Json)).collect();
        }
        let entries: Vec<(&AlertEvent, &Fields)> = batch.iter().zip(fields.iter()).collect();
        vec![card(&entries).to_string()]
    }
}

/// Longest value of an enrichment fact on the card.
const EXTRA_VALUE_MAX: usize = 512;

/// `text` with the characters Teams reads as Markdown or HTML (links, emphasis, code,
/// mentions) backslash-escaped, so the text shows as written.
fn markdown_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(
            c,
            '\\' | '*' | '_' | '[' | ']' | '(' | ')' | '`' | '~' | '<' | '>' | '#' | '|' | '&'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The Teams colour name of an alert (`Attention` red, `Warning`, `Good`, `Accent`).
fn tone(event: &AlertEvent) -> &'static str {
    use gammity_config::model::AlertSeverity as S;
    if event.is_resolution() {
        return "Good";
    }
    match event.severity() {
        S::Critical => "Attention",
        S::Warning => "Warning",
        S::Info => "Accent",
    }
}

/// The message with one Adaptive Card: per alert a bold headline, the reason, the facts and
/// a button to the stream.
pub(super) fn card(entries: &[(&AlertEvent, &Fields)]) -> Value {
    let mut body = Vec::new();
    let mut actions = Vec::new();
    for (i, (event, fields)) in entries.iter().enumerate() {
        let mut block = vec![json!({
            "type": "TextBlock",
            "text": headline(fields),
            "weight": "Bolder",
            "size": "Medium",
            "color": tone(event),
            "wrap": true,
            "separator": i > 0,
        })];
        if !fields.reason.is_empty() {
            block.push(json!({ "type": "TextBlock", "text": fields.reason, "wrap": true }));
        }
        let mut facts: Vec<Value> = facts(fields)
            .into_iter()
            .map(|(title, value)| json!({ "title": title, "value": value }))
            .collect();
        // Fields of an `alert.enrich` hook: one more fact per key, escaped because Teams
        // reads facts as Markdown (a value must not hide a link or restyle the card).
        for (key, value) in extra_capped(fields, EXTRA_VALUE_MAX) {
            facts.push(json!({
                "title": markdown_escape(&key),
                "value": markdown_escape(&value),
            }));
        }
        if !facts.is_empty() {
            block.push(json!({ "type": "FactSet", "facts": facts }));
        }
        body.extend(block);
        if !fields.url.is_empty() && actions.len() < 4 {
            actions.push(json!({
                "type": "Action.OpenUrl",
                "title": if entries.len() == 1 { "Open in gammity".to_owned() } else { format!("Open {}", fields.stream) },
                "url": fields.url,
            }));
        }
    }
    let mut content = json!({
        "$schema": "http://adaptivecards.io/schemas/adaptive-card.json",
        "type": "AdaptiveCard",
        "version": "1.4",
        "body": body,
    });
    if !actions.is_empty() {
        content["actions"] = json!(actions);
    }
    json!({
        "type": "message",
        "attachments": [{
            "contentType": "application/vnd.microsoft.card.adaptive",
            "contentUrl": null,
            "content": content,
        }],
    })
}

impl Delivery for Teams {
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
