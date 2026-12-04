//! The HTTP transport of the common contract: a signed JSON `POST`, no redirects followed,
//! TLS verified, and the status table of docs/hooks.md:
//!
//! | Answer | Outcome |
//! |---|---|
//! | `200` with a JSON object | [`HookAnswer::Answer`] |
//! | `204`, or `200` with an empty body or `{}` | [`HookAnswer::NoOpinion`] |
//! | `4xx` with an optional `{ "reason": "..." }` | [`HookAnswer::Refused`] |
//! | any other status (`3xx`, `5xx`, other `2xx`) | [`HookFailure::Status`] |
//!
//! A notify call ([`super::CallOpts::notify`]) differs: any `2xx` acknowledges (the body is
//! not read), and `408` and `429` are [`HookFailure::Status`] (to be retried).
//!
//! The time limit, the slots and the breaker are the caller's ([`super::call`]).

use std::error::Error as _;

use gammity_config::model::HookEndpoint;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use ring::hmac;

use super::call::{HookAnswer, HookFailure, Reading, classify_answer, refusal_reason};
use super::sign;

/// One hook endpoint reached over HTTP.
pub(crate) struct HttpTransport {
    url: reqwest::Url,
    client: reqwest::Client,
    key: Option<hmac::Key>,
}

impl std::fmt::Debug for HttpTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the URL: it may carry a key.
        f.debug_struct("HttpTransport")
            .field("signed", &self.key.is_some())
            .finish_non_exhaustive()
    }
}

impl HttpTransport {
    /// The transport of `def` with its `url`.
    ///
    /// # Errors
    ///
    /// Why the definition cannot be used (an invalid URL, an unresolvable secret or header):
    /// the hook is then `broken`. Never contains the URL or a secret value.
    pub(crate) fn new(def: &HookEndpoint, url: &str) -> Result<Self, String> {
        let url = reqwest::Url::parse(url).map_err(|_| "invalid url".to_owned())?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err("the url must start with http:// or https://".to_owned());
        }
        let mut headers = HeaderMap::new();
        for (name, value) in def.headers() {
            let header = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| format!("invalid header name `{name}`"))?;
            let value = value
                .resolve()
                .map_err(|e| format!("header `{name}`: {e}"))?;
            let mut value = HeaderValue::from_str(&value)
                .map_err(|_| format!("invalid value for header `{name}`"))?;
            value.set_sensitive(true);
            headers.insert(header, value);
        }
        let key = match def.secret() {
            Some(secret) => {
                let raw = secret.resolve().map_err(|e| format!("secret: {e}"))?;
                Some(sign::key(raw.as_bytes()))
            }
            None => None,
        };
        crate::auth::backend::install_crypto_provider();
        let client = reqwest::Client::builder()
            .user_agent(gammity_core::USER_AGENT)
            .default_headers(headers)
            // A redirect would carry the signed request and its headers to another host.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("cannot build the HTTP client: {}", e.without_url()))?;
        Ok(Self { url, client, key })
    }

    /// Posts `body` and reads the answer as `reading` says.
    pub(crate) async fn send(
        &self,
        point: &str,
        delivery: &str,
        body: Vec<u8>,
        reading: Reading,
    ) -> Result<HookAnswer, HookFailure> {
        let Reading {
            cap,
            default_cap,
            notify,
        } = reading;
        let builder = sign::add_hook_headers(
            self.client
                .post(self.url.clone())
                .header(CONTENT_TYPE, "application/json"),
            point,
            delivery,
            self.key.as_ref(),
            &body,
        );
        let mut response = builder.body(body).send().await.map_err(transport)?;
        let status = response.status().as_u16();
        match status {
            // The batch is acknowledged; the body means nothing.
            200..=299 if notify => Ok(HookAnswer::NoOpinion),
            408 | 429 if notify => Err(HookFailure::Status(status)),
            200 => {
                let bytes = read_capped(&mut response, cap).await?;
                classify_answer(bytes, default_cap)
            }
            204 => Ok(HookAnswer::NoOpinion),
            400..=499 => {
                // The reason is a nicety: a refusal stands whatever its body is.
                let bytes = read_capped(&mut response, default_cap)
                    .await
                    .unwrap_or_default();
                Ok(HookAnswer::Refused {
                    status,
                    reason: refusal_reason(&bytes),
                })
            }
            other => Err(HookFailure::Status(other)),
        }
    }
}

/// The body, refusing more than `cap` bytes.
async fn read_capped(response: &mut reqwest::Response, cap: usize) -> Result<Vec<u8>, HookFailure> {
    if response
        .content_length()
        .is_some_and(|n| n > u64::try_from(cap).unwrap_or(u64::MAX))
    {
        return Err(HookFailure::TooLarge);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        if body.len() + chunk.len() > cap {
            return Err(HookFailure::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn transport(e: reqwest::Error) -> HookFailure {
    if e.is_timeout() {
        HookFailure::Timeout
    } else {
        // Without the URL: it may carry a key. The causes say what went wrong ("connection
        // refused"); they name no URL.
        let e = e.without_url();
        let mut message = e.to_string();
        let mut source = e.source();
        while let Some(cause) = source {
            message.push_str(": ");
            message.push_str(&cause.to_string());
            source = cause.source();
        }
        HookFailure::Transport(message)
    }
}
