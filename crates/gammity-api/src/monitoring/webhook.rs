//! Webhook exporter: one `POST` per event, by default a JSON object (`AlertEvent::to_json`),
//! or the body of the exporter's `template`.
//!
//! The events come from the alert pipeline (`events.rs`) and are queued, retried and counted
//! by the generic sink (`sink.rs`); this file is the delivery only.
//!
//! Every request carries the hook headers of the common contract (`X-Gammity-Hook:
//! event.notify`, the payload version, and a delivery id that stays the same on every retry
//! of one event) and, with a `secret`, the signature over the body as sent (docs/hooks.md).
//! The body itself is unchanged.

use std::time::Duration;

use gammity_config::alert_template::is_json_content_type;
use gammity_config::model::WebhookExporter;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use super::events::AlertEvent;
use super::http_client;
use super::sink::{Context, Delivery, DeliveryError};
use super::template::{Escape, Template};

/// Delivers events to a URL.
#[derive(Debug)]
pub(crate) struct Webhook {
    client: reqwest::Client,
    url: String,
    headers: HeaderMap,
    content_type: String,
    template: Option<Template>,
    json: bool,
    /// Signs the requests (`secret`).
    key: Option<ring::hmac::Key>,
    ctx: Context,
}

impl Webhook {
    /// The delivery of `cfg`.
    ///
    /// # Errors
    ///
    /// A header that cannot be resolved or is not valid, a bad template, or no HTTP client.
    pub(super) fn new(cfg: &WebhookExporter, ctx: Context) -> Result<Self, String> {
        let client = http_client(Duration::from_secs(u64::from(cfg.timeout_s)))?;
        let mut headers = HeaderMap::new();
        for (name, value) in &cfg.headers {
            let resolved = value
                .resolve()
                .map_err(|e| format!("header {name}: {e}"))?
                .into_owned();
            let (Ok(n), Ok(mut v)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(&resolved),
            ) else {
                return Err(format!("header {name} is not valid"));
            };
            v.set_sensitive(true);
            headers.insert(n, v);
        }
        let key = match &cfg.secret {
            Some(secret) => {
                let raw = secret.resolve().map_err(|e| format!("secret: {e}"))?;
                Some(crate::hooks::sign::key(raw.as_bytes()))
            }
            None => None,
        };
        let content_type = cfg
            .content_type
            .clone()
            .unwrap_or_else(|| "application/json".to_owned());
        let template = cfg
            .template
            .as_deref()
            .map(Template::parse)
            .transpose()
            .map_err(|e| format!("template: {e}"))?;
        Ok(Self {
            client,
            url: cfg.url.clone(),
            headers,
            json: is_json_content_type(&content_type),
            content_type,
            template,
            key,
            ctx,
        })
    }

    /// The request body of `event`.
    fn body(&self, event: &AlertEvent) -> String {
        match &self.template {
            Some(t) => t.render(
                &self.ctx.fields(event),
                if self.json {
                    Escape::Json
                } else {
                    Escape::None
                },
            ),
            None => event.to_json(self.ctx.host()).to_string(),
        }
    }
}

impl Delivery for Webhook {
    async fn deliver(&self, batch: &[AlertEvent]) -> Result<(), DeliveryError> {
        for event in batch {
            let body = self.body(event);
            let delivery = event
                .delivery
                .clone()
                .unwrap_or_else(crate::hooks::sign::delivery_id);
            let builder = self
                .client
                .post(&self.url)
                .headers(self.headers.clone())
                .header(reqwest::header::CONTENT_TYPE, &self.content_type);
            let result = crate::hooks::sign::add_hook_headers(
                builder,
                "event.notify",
                &delivery,
                self.key.as_ref(),
                body.as_bytes(),
            )
            .body(body)
            .send()
            .await;
            match result {
                Ok(r) if r.status().is_success() => {}
                Ok(r) => return Err(DeliveryError::transient(format!("HTTP {}", r.status()))),
                Err(e) => return Err(DeliveryError::transient(e.without_url().to_string())),
            }
        }
        Ok(())
    }
}
