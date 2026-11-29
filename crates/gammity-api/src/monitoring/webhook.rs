//! Webhook exporter: one JSON `POST` per event.
//!
//! Events come from three places: the failover event bus (`input_switch`, `input_down`,
//! `input_up`, `all_failed`), a once-a-second look at the stream states (`stream_onair`,
//! `stream_offair`) and the error counters (`errors_high`). They go into a bounded queue
//! that a sender task empties; delivery is retried with exponential backoff and an event is
//! dropped after `retries` failed retries, and the oldest events are dropped when the queue
//! is full, so a dead receiver never costs memory or time on the producing side.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gammity_config::model::{WebhookEvent, WebhookExporter};
use gammity_core::StreamEventKind;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;

use super::{http_client, rfc3339_utc};
use crate::ApiState;
use crate::dto::StreamState;
use crate::session_stats::SessionEvent;
use crate::session_stats::record::parse_rfc3339;

/// First retry delay; doubles per retry.
const BACKOFF_START: Duration = Duration::from_secs(1);
/// Longest retry delay.
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// How often the stream states are looked at.
const POLL: Duration = Duration::from_secs(1);

/// One event to deliver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// What happened.
    pub kind: WebhookEvent,
    /// The stream.
    pub stream: String,
    /// When, Unix milliseconds.
    pub at_ms: u64,
    /// The input concerned.
    pub input: Option<String>,
    /// The previous input of a switch.
    pub from: Option<String>,
    /// Why, for people.
    pub reason: Option<String>,
    /// A number belonging to the event (errors in the last minute).
    pub value: Option<u64>,
    /// The session of a `session_start` or `session_end` event.
    pub session: Option<Value>,
}

impl Event {
    fn new(kind: WebhookEvent, stream: &str) -> Self {
        Self {
            kind,
            stream: stream.to_owned(),
            at_ms: now_ms(),
            input: None,
            from: None,
            reason: None,
            value: None,
            session: None,
        }
    }

    /// The posted JSON.
    #[must_use]
    pub fn to_json(&self, host: Option<&str>) -> Value {
        let mut v = json!({
            "source": "gammity",
            "version": env!("CARGO_PKG_VERSION"),
            "event": self.kind.as_str(),
            "stream": self.stream,
            "time_ms": self.at_ms,
            "time": rfc3339_utc(UNIX_EPOCH + Duration::from_millis(self.at_ms)),
        });
        let o = v.as_object_mut();
        if let Some(o) = o {
            if let Some(h) = host {
                o.insert("host".into(), json!(h));
            }
            if let Some(x) = &self.input {
                o.insert("input".into(), json!(x));
            }
            if let Some(x) = &self.from {
                o.insert("from".into(), json!(x));
            }
            if let Some(x) = &self.reason {
                o.insert("reason".into(), json!(x));
            }
            if let Some(x) = self.value {
                o.insert("value".into(), json!(x));
            }
            if let Some(x) = &self.session {
                o.insert("session".into(), x.clone());
            }
        }
        v
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// A bounded queue of events; pushing never blocks and never fails.
#[derive(Debug)]
pub struct Queue {
    items: Mutex<VecDeque<Event>>,
    capacity: usize,
    notify: Notify,
    dropped: AtomicU64,
}

impl Queue {
    /// A queue holding at most `capacity` events.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            items: Mutex::new(VecDeque::new()),
            capacity: capacity.max(1),
            notify: Notify::new(),
            dropped: AtomicU64::new(0),
        }
    }

    /// Adds an event; when the queue is full the oldest event is dropped.
    pub fn push(&self, event: Event) {
        let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
        if items.len() >= self.capacity {
            items.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        items.push_back(event);
        drop(items);
        self.notify.notify_one();
    }

    /// Events dropped because the queue was full.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Number of events waiting.
    #[must_use]
    pub fn len(&self) -> usize {
        self.items
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// True when nothing waits.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn pop(&self) -> Option<Event> {
        self.items
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }

    async fn next(&self) -> Event {
        loop {
            if let Some(e) = self.pop() {
                return e;
            }
            self.notify.notified().await;
        }
    }
}

/// The events of the exporter's selection (all when the list is empty, except the session
/// events: they are one event per viewer, so they are only sent when listed).
fn wants(cfg: &WebhookExporter, kind: WebhookEvent) -> bool {
    let per_viewer = matches!(kind, WebhookEvent::SessionStart | WebhookEvent::SessionEnd);
    cfg.events.contains(&kind) || (cfg.events.is_empty() && !per_viewer)
}

/// Feeds `queue` with the starts and ends of client sessions.
async fn session_events(
    cfg: &WebhookExporter,
    api: &ApiState,
    queue: &Queue,
    cancel: &CancellationToken,
) {
    let (start, end) = (
        wants(cfg, WebhookEvent::SessionStart),
        wants(cfg, WebhookEvent::SessionEnd),
    );
    if !start && !end {
        return;
    }
    let mut rx = api.session_stats().subscribe();
    loop {
        let event = tokio::select! {
            () = cancel.cancelled() => return,
            e = rx.recv() => e,
        };
        match event {
            Ok(SessionEvent::Started(s)) if start => {
                let mut ev = Event::new(WebhookEvent::SessionStart, &s.stream);
                ev.at_ms = u64::try_from(s.started_at_ms).unwrap_or(0);
                ev.session = Some(json!({
                    "id": s.id,
                    "output": s.output,
                    "protocol": s.protocol,
                    "user": s.user,
                    "ip": s.ip,
                    "started_at": s.started_at,
                }));
                queue.push(ev);
            }
            Ok(SessionEvent::Ended(r)) if end => {
                let mut ev = Event::new(WebhookEvent::SessionEnd, &r.stream);
                ev.at_ms = parse_rfc3339(&r.ended_at)
                    .and_then(|ms| u64::try_from(ms).ok())
                    .unwrap_or_else(now_ms);
                ev.reason = Some(r.end_reason.clone());
                ev.session = serde_json::to_value(&*r).ok();
                queue.push(ev);
            }
            Ok(_) => {}
            Err(RecvError::Lagged(n)) => {
                tracing::warn!(exporter = %cfg.id, missed = n, "webhook missed session events");
            }
            Err(RecvError::Closed) => return,
        }
    }
}

/// Feeds `queue` with the failover and quality events of the bus.
async fn bus_events(
    cfg: &WebhookExporter,
    api: &ApiState,
    queue: &Queue,
    cancel: &CancellationToken,
) {
    let mut rx = api.runtime().events().subscribe();
    loop {
        let event = tokio::select! {
            () = cancel.cancelled() => return,
            e = rx.recv() => e,
        };
        let e = match event {
            Ok(e) => e,
            Err(RecvError::Lagged(n)) => {
                tracing::warn!(exporter = %cfg.id, missed = n, "webhook missed failover events");
                continue;
            }
            Err(RecvError::Closed) => return,
        };
        let kind = match e.kind {
            StreamEventKind::InputSwitch => WebhookEvent::InputSwitch,
            StreamEventKind::InputDown => WebhookEvent::InputDown,
            StreamEventKind::InputUp => WebhookEvent::InputUp,
            StreamEventKind::AllFailed => WebhookEvent::AllFailed,
            StreamEventKind::BlackStart => WebhookEvent::BlackStart,
            StreamEventKind::BlackEnd => WebhookEvent::BlackEnd,
            StreamEventKind::FreezeStart => WebhookEvent::FreezeStart,
            StreamEventKind::FreezeEnd => WebhookEvent::FreezeEnd,
            StreamEventKind::SilenceStart => WebhookEvent::SilenceStart,
            StreamEventKind::SilenceEnd => WebhookEvent::SilenceEnd,
            StreamEventKind::LoudnessOutOfRange => WebhookEvent::LoudnessOutOfRange,
            StreamEventKind::LoudnessInRange => WebhookEvent::LoudnessInRange,
            StreamEventKind::Stopped
            | StreamEventKind::Manual
            | StreamEventKind::RtmpPublishStart
            | StreamEventKind::RtmpPublishEnd => continue,
        };
        if !wants(cfg, kind) {
            continue;
        }
        let mut ev = Event::new(kind, e.stream.as_str());
        ev.at_ms = e.at_ms;
        ev.input = e.input;
        ev.from = e.from;
        ev.reason = Some(e.reason);
        queue.push(ev);
    }
}

/// Watches the stream states and error counters and feeds `queue`.
async fn state_events(
    cfg: &WebhookExporter,
    api: &ApiState,
    queue: &Queue,
    cancel: &CancellationToken,
) {
    let want_air = wants(cfg, WebhookEvent::StreamOnair) || wants(cfg, WebhookEvent::StreamOffair);
    let threshold = cfg
        .errors_threshold
        .filter(|_| wants(cfg, WebhookEvent::ErrorsHigh))
        .map(u64::from);
    if !want_air && threshold.is_none() {
        return;
    }
    // The last known state; the first look only records it.
    let mut onair: HashMap<String, bool> = HashMap::new();
    let mut high: HashMap<String, bool> = HashMap::new();
    let mut tick = tokio::time::interval(POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            _ = tick.tick() => {}
        }
        let rows = api.hub().rows();
        onair.retain(|id, _| rows.iter().any(|r| &r.id == id));
        high.retain(|id, _| rows.iter().any(|r| &r.id == id));
        for row in &rows {
            // Only a stream that is delivering or failing changes state; a stream that is
            // starting, turned off or idle (on demand) keeps its last state.
            let now = match row.status {
                StreamState::Onair => Some(true),
                StreamState::Error => Some(false),
                _ => None,
            };
            if let Some(now) = now {
                match onair.insert(row.id.clone(), now) {
                    Some(before) if before != now => {
                        let kind = if now {
                            WebhookEvent::StreamOnair
                        } else {
                            WebhookEvent::StreamOffair
                        };
                        if wants(cfg, kind) {
                            let mut ev = Event::new(kind, &row.id);
                            ev.reason = row.issue.clone();
                            queue.push(ev);
                        }
                    }
                    _ => {}
                }
            }
            if let Some(limit) = threshold {
                let is_high = row.cc_errors_1m >= limit;
                let was_high = high.insert(row.id.clone(), is_high).unwrap_or(false);
                if is_high && !was_high {
                    let mut ev = Event::new(WebhookEvent::ErrorsHigh, &row.id);
                    ev.value = Some(row.cc_errors_1m);
                    ev.reason = Some(format!(
                        "{} continuity errors in the last minute (threshold {limit})",
                        row.cc_errors_1m
                    ));
                    queue.push(ev);
                }
            }
        }
    }
}

/// Posts the queued events one after the other.
async fn send_loop(
    cfg: &WebhookExporter,
    client: &reqwest::Client,
    headers: &HeaderMap,
    queue: &Queue,
    cancel: &CancellationToken,
) {
    let host = crate::sys::hostname();
    loop {
        let event = tokio::select! {
            () = cancel.cancelled() => return,
            e = queue.next() => e,
        };
        let body = event.to_json(host.as_deref());
        let mut delay = BACKOFF_START;
        let mut attempt = 0u32;
        loop {
            let result = tokio::select! {
                () = cancel.cancelled() => return,
                r = client
                    .post(&cfg.url)
                    .headers(headers.clone())
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(body.to_string())
                    .send() => r,
            };
            let error = match result {
                Ok(r) if r.status().is_success() => break,
                Ok(r) => format!("HTTP {}", r.status()),
                Err(e) => e.without_url().to_string(),
            };
            if attempt >= cfg.retries {
                tracing::warn!(
                    exporter = %cfg.id, event = event.kind.as_str(), stream = %event.stream,
                    "webhook event dropped after {} attempts: {error}", attempt + 1
                );
                break;
            }
            attempt += 1;
            tracing::debug!(exporter = %cfg.id, "webhook delivery failed ({error}), retrying in {delay:?}");
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(delay) => {}
            }
            delay = (delay * 2).min(BACKOFF_MAX);
        }
    }
}

pub(super) async fn run(cfg: WebhookExporter, api: ApiState, cancel: CancellationToken) {
    let id = cfg.id.clone();
    let client = match http_client(Duration::from_secs(u64::from(cfg.timeout_s))) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(exporter = %id, "{e}");
            return;
        }
    };
    let mut headers = HeaderMap::new();
    for (name, value) in &cfg.headers {
        let resolved = match value.resolve() {
            Ok(v) => v.into_owned(),
            Err(e) => {
                tracing::error!(exporter = %id, "header {name}: {e}; the exporter does not start");
                return;
            }
        };
        let (Ok(n), Ok(mut v)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(&resolved),
        ) else {
            tracing::error!(exporter = %id, "header {name} is not valid; the exporter does not start");
            return;
        };
        v.set_sensitive(true);
        headers.insert(n, v);
    }
    let queue = Arc::new(Queue::new(usize::try_from(cfg.queue).unwrap_or(usize::MAX)));
    let cfg = Arc::new(cfg);
    let producers = {
        let (cfg, api, queue, cancel) = (
            Arc::clone(&cfg),
            api.clone(),
            Arc::clone(&queue),
            cancel.clone(),
        );
        tokio::spawn(async move {
            tokio::join!(
                bus_events(&cfg, &api, &queue, &cancel),
                state_events(&cfg, &api, &queue, &cancel),
                session_events(&cfg, &api, &queue, &cancel)
            );
        })
    };
    send_loop(&cfg, &client, &headers, &queue, &cancel).await;
    producers.abort();
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_full_queue_drops_the_oldest_event() {
        let q = Queue::new(2);
        for s in ["a", "b", "c"] {
            q.push(Event::new(WebhookEvent::StreamOffair, s));
        }
        assert_eq!(q.len(), 2);
        assert_eq!(q.dropped(), 1);
        assert_eq!(q.pop().unwrap().stream, "b");
        assert_eq!(q.pop().unwrap().stream, "c");
        assert!(q.is_empty());
    }

    #[test]
    fn the_posted_json_has_the_documented_fields() {
        let mut e = Event::new(WebhookEvent::InputSwitch, "news");
        e.at_ms = 1_795_865_696_789;
        e.input = Some("backup".into());
        e.from = Some("main".into());
        e.reason = Some("no data".into());
        let v = e.to_json(Some("edge1"));
        assert_eq!(v["event"], "input_switch");
        assert_eq!(v["stream"], "news");
        assert_eq!(v["input"], "backup");
        assert_eq!(v["from"], "main");
        assert_eq!(v["host"], "edge1");
        assert_eq!(v["time"], "2026-11-28T11:34:56.789Z");
        assert!(v.get("value").is_none());
        assert!(v.get("session").is_none());
    }

    #[test]
    fn session_events_are_only_sent_when_listed() {
        let mut cfg = WebhookExporter {
            id: "w".into(),
            enabled: true,
            url: "http://127.0.0.1:9/".into(),
            headers: std::collections::BTreeMap::new(),
            events: Vec::new(),
            errors_threshold: None,
            timeout_s: 5,
            retries: 5,
            queue: 10,
        };
        assert!(wants(&cfg, WebhookEvent::InputSwitch));
        assert!(!wants(&cfg, WebhookEvent::SessionStart));
        assert!(!wants(&cfg, WebhookEvent::SessionEnd));
        cfg.events = vec![WebhookEvent::SessionEnd];
        assert!(wants(&cfg, WebhookEvent::SessionEnd));
        assert!(!wants(&cfg, WebhookEvent::SessionStart));
        assert!(!wants(&cfg, WebhookEvent::InputSwitch));

        let mut e = Event::new(WebhookEvent::SessionEnd, "news");
        e.session = Some(json!({ "id": "1-2", "bytes": 5 }));
        let v = e.to_json(None);
        assert_eq!(v["event"], "session_end");
        assert_eq!(v["session"]["id"], "1-2");
    }
}
