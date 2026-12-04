//! `alert.enrich`: extra fields for an alert, asked in the sink worker of an exporter (R3-7).
//!
//! An exporter with `enrich` asks its hook once per event, when the sink takes the event from
//! its queue (not per delivery attempt, and never on the side of the alert producer). The
//! answer is `{ "fields": { ... }, "suppress": false }`:
//!
//! - `fields`: at most [`MAX_FIELDS`] entries, keys `^[a-z][a-z0-9_]{0,31}$`, values strings,
//!   numbers or booleans. They end up in `AlertEvent::extra`: the webhook body (`extra`),
//!   templates (`{{extra.<key>}}`) and the lines of the text exporters. A string is cleaned
//!   of control characters and cut to [`VALUE_MAX`] bytes. An answer that breaks a rule is
//!   not used at all.
//! - `suppress: true` drops the event for this exporter, but only when the binding has
//!   `may_suppress: true`; without it the flag is ignored (the fields are still used).
//!
//! Whatever goes wrong (a failing, slow, disabled or refusing hook, an unusable answer) the
//! alert goes out unchanged; the delay is at most `timeout_ms` of the hook. Session events and
//! test messages are never sent to the hook. `cache_s` of the endpoint reuses an answer for
//! the same event kind, stream and input.
//!
//! The request is `{ "exporter": "<id>", "event": <the webhook JSON of the event> }`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gammity_config::alert_template::is_extra_key;
use gammity_config::model::{AlertEnrich, HookEndpoint, WebhookEvent};
use serde_json::{Value, json};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{CallOpts, HookAnswer, HookCaller};
use crate::ApiState;
use crate::monitoring::AlertEvent;
use crate::monitoring::sink::SinkStats;

/// Most fields of one answer.
pub const MAX_FIELDS: usize = 32;
/// Longest value of a string field, in bytes.
pub const VALUE_MAX: usize = 1024;
/// Most answers kept by the cache of one exporter.
const CACHE_MAX: usize = 1024;

/// Starts the background work of this hook point (nothing: it runs in the sinks).
pub fn start(_state: &ApiState, _cancel: CancellationToken) {}

/// What a hook said about an alert, checked.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Enrichment {
    /// The fields to add.
    pub extra: BTreeMap<String, Value>,
    /// The hook asks to drop the alert.
    pub suppress: bool,
}

/// Checks the answer of the hook.
///
/// # Errors
///
/// Why the answer cannot be used: not an object, `fields` or `suppress` of the wrong type, too
/// many fields, a bad key or a value that is not a string, number or boolean.
pub fn parse_answer(body: &[u8]) -> Result<Enrichment, String> {
    let answer: Value = serde_json::from_slice(body).map_err(|_| "not a JSON object")?;
    let Some(answer) = answer.as_object() else {
        return Err("not a JSON object".to_owned());
    };
    let suppress = match answer.get("suppress") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("suppress is not true or false".to_owned()),
    };
    let mut extra = BTreeMap::new();
    match answer.get("fields") {
        None | Some(Value::Null) => {}
        Some(Value::Object(fields)) => {
            if fields.len() > MAX_FIELDS {
                return Err(format!("more than {MAX_FIELDS} fields"));
            }
            for (key, value) in fields {
                if !is_extra_key(key) {
                    return Err(format!("field name {key:?} is not allowed"));
                }
                let value = match value {
                    Value::String(s) => Value::String(clean(s)),
                    Value::Number(_) | Value::Bool(_) => value.clone(),
                    _ => return Err(format!("field {key:?} is not a string, number or boolean")),
                };
                extra.insert(key.clone(), value);
            }
        }
        Some(_) => return Err("fields is not an object".to_owned()),
    }
    Ok(Enrichment { extra, suppress })
}

/// `text` without control characters (each becomes a space), cut to [`VALUE_MAX`] bytes.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(VALUE_MAX));
    for c in text.chars() {
        let c = if c.is_control() { ' ' } else { c };
        if out.len() + c.len_utf8() > VALUE_MAX {
            break;
        }
        out.push(c);
    }
    out
}

/// What an answer is kept under: the event kind, the stream and the input.
type CacheKey = (WebhookEvent, String, Option<String>);

type Provider = dyn Fn() -> Option<Arc<HookCaller>> + Send + Sync;

/// The `enrich` binding of one running exporter. Cheap to clone; clones share the cache.
#[derive(Clone)]
pub struct Enricher {
    inner: Arc<Inner>,
}

struct Inner {
    exporter: String,
    hook: String,
    may_suppress: bool,
    host: Option<String>,
    /// The caller of the hook in the running config (looked up per event, so a changed or
    /// removed endpoint is followed).
    provider: Box<Provider>,
    cache: Mutex<HashMap<CacheKey, (Instant, Arc<Enrichment>)>>,
}

impl std::fmt::Debug for Enricher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Enricher")
            .field("exporter", &self.inner.exporter)
            .field("hook", &self.inner.hook)
            .field("may_suppress", &self.inner.may_suppress)
            .finish_non_exhaustive()
    }
}

/// Whether an event is sent to the hook at all: not session events, not test messages.
fn asks(event: &AlertEvent) -> bool {
    !event.test
        && !matches!(
            event.kind,
            WebhookEvent::SessionStart | WebhookEvent::SessionEnd
        )
}

impl Enricher {
    /// The binding `binding` of exporter `exporter`, finding its hook through `provider`.
    pub(crate) fn new(
        exporter: &str,
        binding: &AlertEnrich,
        host: Option<String>,
        provider: impl Fn() -> Option<Arc<HookCaller>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                exporter: exporter.to_owned(),
                hook: binding.hook.clone(),
                may_suppress: binding.may_suppress,
                host,
                provider: Box::new(provider),
                cache: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// The binding of `exporter` as the running system has it: the hook is looked up in the
    /// live config for every event.
    pub(crate) fn for_exporter(
        api: &ApiState,
        exporter: &str,
        binding: &AlertEnrich,
        host: Option<String>,
    ) -> Self {
        let api = api.clone();
        let hook = binding.hook.clone();
        Self::new(exporter, binding, host, move || {
            api.hooks().get(&api.config().config(), &hook)
        })
    }

    /// Enriches `event` for the exporter: the event with its `extra` set, or `None` when the
    /// hook suppressed it (and the binding allows that). Counts in `stats`. Waits for the hook
    /// at most its `timeout_ms`.
    pub async fn apply(&self, mut event: AlertEvent, stats: &SinkStats) -> Option<AlertEvent> {
        if !asks(&event) {
            return Some(event);
        }
        let inner = &self.inner;
        let Some(caller) = (inner.provider)() else {
            // The binding names a hook that is not there (validation refuses that, so this
            // is a config that changed under us).
            stats.note_enrich_failed();
            return Some(event);
        };
        if !caller.def().enabled() {
            return Some(event);
        }
        let ttl = match caller.def() {
            HookEndpoint::AlertEnrich(e) => Duration::from_secs(u64::from(e.cache_s)),
            _ => Duration::ZERO,
        };
        let key: CacheKey = (event.kind, event.stream.clone(), event.input.clone());
        let cached = (!ttl.is_zero()).then(|| inner.cached(&key)).flatten();
        let enrichment = match cached {
            Some(e) => e,
            None => {
                let request = json!({
                    "exporter": inner.exporter,
                    "event": event.to_json(inner.host.as_deref()),
                });
                let result = caller.call(&request, CallOpts::validate()).await;
                let parsed = match result {
                    Ok(HookAnswer::Answer(body)) => parse_answer(&body),
                    // No opinion: the alert goes out as it is, and nothing went wrong.
                    Ok(HookAnswer::NoOpinion) => return Some(event),
                    Ok(HookAnswer::Refused { .. }) => Err("the hook refused".to_owned()),
                    Err(failure) => Err(failure.to_string()),
                };
                match parsed {
                    Ok(e) => {
                        let e = Arc::new(e);
                        if !ttl.is_zero() {
                            inner.remember(key, ttl, &e);
                        }
                        e
                    }
                    Err(why) => {
                        stats.note_enrich_failed();
                        tracing::debug!(
                            exporter = %inner.exporter, hook = %inner.hook,
                            "alert goes out unchanged: {why}"
                        );
                        return Some(event);
                    }
                }
            }
        };
        if enrichment.suppress {
            if inner.may_suppress {
                stats.note_enrich_suppressed();
                tracing::info!(
                    exporter = %inner.exporter, hook = %inner.hook,
                    event = event.event_name(), stream = %event.stream,
                    "alert dropped by the enrich hook"
                );
                return None;
            }
            tracing::debug!(
                exporter = %inner.exporter, hook = %inner.hook,
                "the hook asked to suppress the alert, but `may_suppress` is off"
            );
        }
        if !enrichment.extra.is_empty() {
            event.extra = Some(enrichment.extra.clone());
            stats.note_enriched();
        }
        Some(event)
    }
}

impl Inner {
    fn cached(&self, key: &CacheKey) -> Option<Arc<Enrichment>> {
        let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let (until, e) = cache.get(key)?;
        (Instant::now() < *until).then(|| Arc::clone(e))
    }

    fn remember(&self, key: CacheKey, ttl: Duration, enrichment: &Arc<Enrichment>) {
        let now = Instant::now();
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= CACHE_MAX {
            cache.retain(|_, (until, _)| *until > now);
            if cache.len() >= CACHE_MAX {
                cache.clear();
            }
        }
        cache.insert(key, (now + ttl, Arc::clone(enrichment)));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn parse(v: &Value) -> Result<Enrichment, String> {
        parse_answer(v.to_string().as_bytes())
    }

    #[test]
    fn a_good_answer_is_taken_over() {
        let e = parse(&json!({
            "fields": { "customer": "ACME", "tier": 2, "paid": true, "runbook": "https://wiki.example.net/r/42" },
            "suppress": false
        }))
        .unwrap();
        assert!(!e.suppress);
        assert_eq!(e.extra.len(), 4);
        assert_eq!(e.extra["tier"], json!(2));
        assert_eq!(e.extra["paid"], json!(true));
        // Nothing at all is fine too.
        assert!(parse(&json!({ "suppress": true })).unwrap().suppress);
        assert!(parse(&json!({ "fields": {} })).unwrap().extra.is_empty());
    }

    #[test]
    fn strings_are_cleaned_and_capped() {
        let e =
            parse(&json!({ "fields": { "a": "x\ny\u{7}z\r\t", "b": "é".repeat(2000) } })).unwrap();
        assert_eq!(e.extra["a"], json!("x y z  "));
        let b = e.extra["b"].as_str().unwrap();
        assert_eq!(b.len(), VALUE_MAX);
        assert!(b.chars().all(|c| c == 'é'));
    }

    #[test]
    fn an_answer_that_breaks_a_rule_is_refused_whole() {
        let many: serde_json::Map<String, Value> = (0..=MAX_FIELDS)
            .map(|i| (format!("k{i}"), json!(1)))
            .collect();
        for bad in [
            json!({ "fields": many }),
            json!({ "fields": { "Bad": "x" } }),
            json!({ "fields": { "1a": "x" } }),
            json!({ "fields": { "a-b": "x" } }),
            json!({ "fields": { "a".repeat(33): "x" } }),
            json!({ "fields": { "a": null } }),
            json!({ "fields": { "a": ["x"] } }),
            json!({ "fields": { "a": { "b": 1 } } }),
            json!({ "fields": ["a"] }),
            json!({ "suppress": "yes" }),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
        assert!(parse_answer(b"[1]").is_err());
        assert!(parse_answer(b"nope").is_err());
        let exactly: serde_json::Map<String, Value> = (0..MAX_FIELDS)
            .map(|i| (format!("k{i}"), json!(1)))
            .collect();
        assert_eq!(
            parse(&json!({ "fields": exactly })).unwrap().extra.len(),
            MAX_FIELDS
        );
    }

    #[test]
    fn only_alerts_are_sent_to_the_hook() {
        assert!(asks(&AlertEvent::new(WebhookEvent::InputSwitch, "s")));
        assert!(!asks(&AlertEvent::new(WebhookEvent::SessionStart, "s")));
        assert!(!asks(&AlertEvent::new(WebhookEvent::SessionEnd, "s")));
        assert!(!asks(&AlertEvent::test_message()));
    }
}
