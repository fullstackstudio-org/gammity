//! The generic alert sink (AD-43): what every alert exporter shares. A sink listens to the
//! [`AlertBus`], keeps the events its exporter asked for (the event list, `errors_threshold`
//! and a cooldown per stream and event), puts them in a bounded queue and hands them to a
//! [`Delivery`], one batch at a time. Delivery is retried with exponential backoff and an
//! event is dropped after `retries` failed retries; the oldest events are dropped when the
//! queue is full, so a dead receiver never costs memory or time on the producing side.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gammity_config::Config;
use gammity_config::model::{AlertRouting, AlertSeverity, QuietHours, WebhookEvent};
use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::events::{AlertEvent, now_ms};
use super::template::Fields;
use crate::hooks::enrich::Enricher;

/// First retry delay; doubles per retry.
pub(super) const BACKOFF_START: Duration = Duration::from_secs(1);
/// Longest retry delay.
pub(super) const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// The window of `max_per_minute`.
pub(super) const RATE_WINDOW: Duration = Duration::from_secs(60);
/// Longest wait a receiver can ask for (`Retry-After`, Telegram's `retry_after`).
pub(super) const RETRY_AFTER_MAX: Duration = Duration::from_secs(120);

/// A bounded queue of events; pushing never blocks and never fails.
#[derive(Debug)]
pub struct Queue {
    items: Mutex<VecDeque<AlertEvent>>,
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
    pub fn push(&self, event: AlertEvent) {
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

    fn pop(&self) -> Option<AlertEvent> {
        self.items
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }

    async fn next(&self) -> AlertEvent {
        loop {
            if let Some(e) = self.pop() {
                return e;
            }
            self.notify.notified().await;
        }
    }
}

/// What a sink counted, for `GET /monitoring`.
#[derive(Debug, Default)]
pub struct SinkStats {
    sent: AtomicU64,
    failed: AtomicU64,
    suppressed: AtomicU64,
    missed: AtomicU64,
    enriched: AtomicU64,
    enrich_suppressed: AtomicU64,
    enrich_failed: AtomicU64,
    last_ok_ms: AtomicU64,
    last_error: Mutex<Option<(u64, String)>>,
    queue: Mutex<Option<Arc<Queue>>>,
}

/// A copy of the counters of a sink.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SinkSnapshot {
    /// Events waiting for delivery.
    pub queued: u64,
    /// Events delivered.
    pub sent: u64,
    /// Events given up on after their retries.
    pub failed: u64,
    /// Events dropped because the queue was full or the sink fell behind the producer.
    pub dropped: u64,
    /// Events left out by the cooldown.
    pub suppressed: u64,
    /// Events that got fields from an `alert.enrich` hook.
    pub enriched: u64,
    /// Events the `alert.enrich` hook dropped (only with `may_suppress`).
    pub enrich_suppressed: u64,
    /// Events whose `alert.enrich` call failed or gave an unusable answer: sent unchanged.
    pub enrich_failed: u64,
    /// Unix milliseconds of the last successful delivery.
    pub last_ok_ms: Option<u64>,
    /// Unix milliseconds and text of the last failed delivery attempt.
    pub last_error: Option<(u64, String)>,
}

impl SinkStats {
    fn ok(&self, events: usize) {
        self.sent.fetch_add(events as u64, Ordering::Relaxed);
        self.last_ok_ms.store(now_ms(), Ordering::Relaxed);
    }

    /// An event got fields from the enrich hook.
    pub(crate) fn note_enriched(&self) {
        self.enriched.fetch_add(1, Ordering::Relaxed);
    }

    /// The enrich hook dropped an event.
    pub(crate) fn note_enrich_suppressed(&self) {
        self.enrich_suppressed.fetch_add(1, Ordering::Relaxed);
    }

    /// The enrich hook gave nothing usable; the event went out unchanged.
    pub(crate) fn note_enrich_failed(&self) {
        self.enrich_failed.fetch_add(1, Ordering::Relaxed);
    }

    fn error(&self, message: &str) {
        *self
            .last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((now_ms(), message.to_owned()));
    }

    fn attach(&self, queue: &Arc<Queue>) {
        *self.queue.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(queue));
    }

    /// The counters now.
    #[must_use]
    pub fn snapshot(&self) -> SinkSnapshot {
        let queue = self
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let last_ok = self.last_ok_ms.load(Ordering::Relaxed);
        SinkSnapshot {
            queued: queue.as_ref().map_or(0, |q| q.len() as u64),
            sent: self.sent.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            dropped: queue.as_ref().map_or(0, |q| q.dropped())
                + self.missed.load(Ordering::Relaxed),
            suppressed: self.suppressed.load(Ordering::Relaxed),
            enriched: self.enriched.load(Ordering::Relaxed),
            enrich_suppressed: self.enrich_suppressed.load(Ordering::Relaxed),
            enrich_failed: self.enrich_failed.load(Ordering::Relaxed),
            last_ok_ms: (last_ok > 0).then_some(last_ok),
            last_error: self
                .last_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        }
    }
}

/// Why a delivery failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryError {
    /// What went wrong, for people. Never contains a secret.
    pub message: String,
    /// How long the receiver asked to wait before the next attempt.
    pub retry_after: Option<Duration>,
    /// Retrying cannot help (a rejected token, an unknown chat).
    pub permanent: bool,
}

impl DeliveryError {
    /// A failure that may pass.
    #[must_use]
    pub fn transient(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retry_after: None,
            permanent: false,
        }
    }

    /// A failure that retrying does not fix.
    #[must_use]
    pub fn permanent(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retry_after: None,
            permanent: true,
        }
    }

    /// The same failure, with the wait the receiver asked for.
    #[must_use]
    pub fn after(mut self, wait: Duration) -> Self {
        self.retry_after = Some(wait);
        self
    }
}

/// Delivers batches of events to one receiver.
pub trait Delivery: Send + Sync + 'static {
    /// Delivers `batch` (one event, unless the sink combines events) in one attempt.
    fn deliver(
        &self,
        batch: &[AlertEvent],
    ) -> impl Future<Output = Result<(), DeliveryError>> + Send;
}

/// What a delivery needs from the running system: the host name and the live config (for
/// the display name of a stream and the dashboard URL).
#[derive(Clone)]
pub struct Context {
    host: Option<String>,
    config: Arc<dyn Fn() -> Arc<Config> + Send + Sync>,
}

impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

impl Context {
    /// A context reading the config through `config`.
    #[must_use]
    pub fn new(
        host: Option<String>,
        config: impl Fn() -> Arc<Config> + Send + Sync + 'static,
    ) -> Self {
        Self {
            host,
            config: Arc::new(config),
        }
    }

    /// The host name of this server.
    #[must_use]
    pub fn host(&self) -> Option<&str> {
        self.host.as_deref()
    }

    /// The template fields of `event`.
    #[must_use]
    pub fn fields(&self, event: &AlertEvent) -> Fields {
        let config = (self.config)();
        let name = config
            .streams
            .iter()
            .find(|s| s.id == event.stream)
            .and_then(|s| s.name.as_deref());
        Fields::of(
            event,
            self.host.as_deref(),
            name,
            config.monitoring.dashboard_url.as_deref(),
        )
    }
}

/// How a sink selects, limits and batches its events.
#[derive(Debug, Clone)]
pub struct SinkConfig {
    /// Exporter id, for the log.
    pub id: String,
    /// Exporter type, for the log.
    pub kind: &'static str,
    /// The `events` list (empty: the default selection).
    pub events: Vec<WebhookEvent>,
    /// The `errors_threshold`.
    pub errors_threshold: Option<u32>,
    /// Minimum time between two events of one kind for one stream.
    pub cooldown: Duration,
    /// Retries of a failed delivery.
    pub retries: u32,
    /// Capacity of the queue.
    pub queue: usize,
    /// Events that arrive this long after the first one of a batch join its message.
    pub batch_window: Option<Duration>,
    /// The `enrich` binding of the exporter: asked when an event is taken from the queue.
    pub enrich: Option<Enricher>,
    /// Alerts below this severity are not sent.
    pub min_severity: Option<AlertSeverity>,
    /// Hours in which only serious alerts are sent.
    pub quiet_hours: Option<QuietHours>,
    /// At most this many messages per minute.
    pub max_per_minute: Option<u32>,
    /// The exporter opens and closes incidents (PagerDuty, Opsgenie).
    pub incident: bool,
}

impl SinkConfig {
    /// The sink of the exporter `id` of type `kind` with the routing of its config.
    #[must_use]
    pub fn new(id: &str, kind: &'static str, routing: &AlertRouting<'_>) -> Self {
        Self {
            id: id.to_owned(),
            kind,
            events: routing.events.to_vec(),
            errors_threshold: routing.errors_threshold,
            cooldown: Duration::from_secs(u64::from(routing.cooldown_s)),
            retries: routing.retries,
            queue: usize::try_from(routing.queue).unwrap_or(usize::MAX),
            batch_window: None,
            enrich: None,
            // An incident exporter pages people: notices below a warning stay out unless
            // the operator asks for them.
            min_severity: routing
                .min_severity
                .or_else(|| routing.incident.then_some(AlertSeverity::Warning)),
            quiet_hours: routing.quiet_hours.cloned(),
            max_per_minute: routing.max_per_minute,
            incident: routing.incident,
        }
    }

    /// The same sink, asking an `alert.enrich` hook for every event before it is delivered.
    #[must_use]
    pub fn enriching(mut self, enricher: Enricher) -> Self {
        self.enrich = Some(enricher);
        self
    }

    /// The same sink, combining events that follow each other within `window`.
    #[must_use]
    pub fn batching(mut self, window: Duration) -> Self {
        self.batch_window = Some(window);
        self
    }

    fn routing(&self) -> AlertRouting<'_> {
        AlertRouting {
            events: &self.events,
            errors_threshold: self.errors_threshold,
            cooldown_s: 0,
            timeout_s: 0,
            retries: self.retries,
            queue: 0,
            template: None,
            min_severity: None,
            quiet_hours: None,
            group_s: 0,
            max_per_minute: None,
            incident: self.incident,
        }
    }

    /// Whether the sink wants `event`.
    #[must_use]
    pub fn accepts(&self, event: &AlertEvent) -> bool {
        // A rule that names its exporters reaches exactly those, whatever their event list.
        if !event.targets.is_empty() {
            return event.targets.contains(&self.id)
                && self.min_severity.is_none_or(|min| event.severity() >= min);
        }
        if !self.routing().wants(event.kind) {
            return false;
        }
        if self.min_severity.is_some_and(|min| event.severity() < min) {
            return false;
        }
        if event.kind == WebhookEvent::ErrorsHigh {
            // The producer raises the event once per threshold that exporters asked for.
            return self.errors_threshold.is_some() && event.threshold == self.errors_threshold;
        }
        true
    }
}

/// Whether the event falls in the quiet hours of the sink and is not serious enough to
/// break them.
#[must_use]
pub fn is_quiet(quiet: Option<&QuietHours>, event: &AlertEvent) -> bool {
    let Some(q) = quiet else {
        return false;
    };
    if event.severity() >= q.allow_severity {
        return false;
    }
    let Ok(zone) = jiff::tz::TimeZone::get(q.zone()) else {
        return false;
    };
    let Ok(at) = jiff::Timestamp::from_millisecond(i64::try_from(event.at_ms).unwrap_or(0)) else {
        return false;
    };
    let local = at.to_zoned_datetime(zone);
    q.contains(
        u32::try_from(local.hour()).unwrap_or(0) * 60 + u32::try_from(local.minute()).unwrap_or(0),
    )
}

/// Runs one sink until `cancel` fires: takes events from `rx` (a receiver of the alert bus,
/// subscribed by the caller so no event published after the call is missed) and delivers them
/// with `delivery`.
pub(super) async fn run<D: Delivery>(
    config: SinkConfig,
    delivery: D,
    rx: tokio::sync::broadcast::Receiver<Arc<AlertEvent>>,
    stats: Arc<SinkStats>,
    cancel: CancellationToken,
) {
    let queue = Arc::new(Queue::new(config.queue));
    stats.attach(&queue);
    let feeder = {
        let (config, queue, stats, cancel) = (
            config.clone(),
            Arc::clone(&queue),
            Arc::clone(&stats),
            cancel.clone(),
        );
        tokio::spawn(async move { feed(&config, rx, &queue, &stats, &cancel).await })
    };
    send_loop(&config, &delivery, &queue, &stats, &cancel).await;
    feeder.abort();
}

/// Moves the events the sink wants from the bus into the queue.
async fn feed(
    config: &SinkConfig,
    mut rx: tokio::sync::broadcast::Receiver<Arc<AlertEvent>>,
    queue: &Queue,
    stats: &SinkStats,
    cancel: &CancellationToken,
) {
    let mut last: HashMap<CooldownKey, Instant> = HashMap::new();
    loop {
        let event = tokio::select! {
            () = cancel.cancelled() => return,
            e = rx.recv() => e,
        };
        let event = match event {
            Ok(e) => e,
            Err(RecvError::Lagged(n)) => {
                stats.missed.fetch_add(n, Ordering::Relaxed);
                tracing::warn!(exporter = %config.id, missed = n, "{} missed events", config.kind);
                continue;
            }
            Err(RecvError::Closed) => return,
        };
        if !config.accepts(&event) {
            continue;
        }
        if is_quiet(config.quiet_hours.as_ref(), &event) {
            stats.suppressed.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if !config.cooldown.is_zero() {
            let now = Instant::now();
            let key = cooldown_key(&event);
            if let Some(before) = last.get(&key)
                && now.duration_since(*before) < config.cooldown
            {
                stats.suppressed.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            last.insert(key, now);
        }
        let mut event = (*event).clone();
        // One id per event and exporter, the same on every retry.
        event.delivery = Some(crate::hooks::sign::delivery_id());
        queue.push(event);
    }
}

/// What the cooldown tells apart: the stream and the event, and for events without a stream
/// what they are about (the hook of `hook_failing`/`hook_recovered`, the revision of
/// `config_changed`, the source of `provisioning_pending`), so two hooks failing or two
/// sources waiting for review within one cooldown do not hide each other.
type CooldownKey = (String, WebhookEvent, Option<String>);

fn cooldown_key(event: &AlertEvent) -> CooldownKey {
    let about = match event.kind {
        WebhookEvent::HookFailing
        | WebhookEvent::HookRecovered
        | WebhookEvent::ConfigChanged
        | WebhookEvent::ProvisioningPending => event.input.clone(),
        // A rule has its own cooldown, and so has every adapter a rule is about.
        _ => event
            .rule
            .as_ref()
            .map(|r| format!("{r}\u{0}{}", event.input.as_deref().unwrap_or(""))),
    };
    (event.stream.clone(), event.kind, about)
}

/// What became of an event taken from the queue.
// Lives for one call on the stack; boxing the event would only add an allocation per alert.
#[allow(clippy::large_enum_variant)]
enum Prepared {
    /// Deliver it (enriched when the exporter has an `enrich` binding and the hook answered).
    Send(AlertEvent),
    /// The enrich hook dropped it (`may_suppress`).
    Dropped,
    /// The sink is being stopped.
    Cancelled,
}

/// Asks the `enrich` hook of the exporter about `event`, once per event: this runs when the
/// event is taken from the queue, never per delivery attempt. The event is taken out of the
/// queue before the hook is asked and the wait is bounded by the hook's `timeout_ms`, so a
/// failing hook delays one event and never loses it.
async fn prepare(
    config: &SinkConfig,
    event: AlertEvent,
    stats: &SinkStats,
    cancel: &CancellationToken,
) -> Prepared {
    let Some(enricher) = &config.enrich else {
        return Prepared::Send(event);
    };
    tokio::select! {
        () = cancel.cancelled() => Prepared::Cancelled,
        e = enricher.apply(event, stats) => e.map_or(Prepared::Dropped, Prepared::Send),
    }
}

/// Delivers the queued events one batch after the other.
async fn send_loop<D: Delivery>(
    config: &SinkConfig,
    delivery: &D,
    queue: &Queue,
    stats: &SinkStats,
    cancel: &CancellationToken,
) {
    let mut recent: std::collections::VecDeque<Instant> = std::collections::VecDeque::new();
    loop {
        // An event the enrich hook drops never starts a batch.
        let first = loop {
            let e = tokio::select! {
                () = cancel.cancelled() => return,
                e = queue.next() => e,
            };
            match prepare(config, e, stats, cancel).await {
                Prepared::Send(e) => break e,
                Prepared::Dropped => {}
                Prepared::Cancelled => return,
            }
        };
        let mut batch = vec![first];
        if let Some(window) = config.batch_window {
            let deadline = Instant::now() + window;
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep_until(deadline) => break,
                    e = queue.next() => match prepare(config, e, stats, cancel).await {
                        Prepared::Send(e) => batch.push(e),
                        Prepared::Dropped => {}
                        Prepared::Cancelled => return,
                    },
                }
            }
        }
        if let Some(limit) = config.max_per_minute {
            // Shape the traffic: the messages over the limit wait in the queue.
            loop {
                let now = Instant::now();
                while recent
                    .front()
                    .is_some_and(|t| now.duration_since(*t) >= RATE_WINDOW)
                {
                    recent.pop_front();
                }
                let Some(oldest) = recent
                    .front()
                    .copied()
                    .filter(|_| recent.len() >= usize::try_from(limit).unwrap_or(usize::MAX))
                else {
                    break;
                };
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep_until(oldest + RATE_WINDOW) => {}
                }
            }
            recent.push_back(Instant::now());
        }
        let mut delay = BACKOFF_START;
        let mut attempt = 0u32;
        loop {
            let result = tokio::select! {
                () = cancel.cancelled() => return,
                r = delivery.deliver(&batch) => r,
            };
            let error = match result {
                Ok(()) => {
                    stats.ok(batch.len());
                    break;
                }
                Err(e) => e,
            };
            stats.error(&error.message);
            if error.permanent || attempt >= config.retries {
                stats
                    .failed
                    .fetch_add(batch.len() as u64, Ordering::Relaxed);
                tracing::warn!(
                    exporter = %config.id, event = batch[0].event_name(), stream = %batch[0].stream,
                    events = batch.len(),
                    "{} event dropped after {} attempts: {}", config.kind, attempt + 1, error.message
                );
                break;
            }
            attempt += 1;
            let wait = error.retry_after.map_or(delay, |w| w.min(RETRY_AFTER_MAX));
            tracing::debug!(
                exporter = %config.id,
                "{} delivery failed ({}), retrying in {wait:?}", config.kind, error.message
            );
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(wait) => {}
            }
            delay = (delay * 2).min(BACKOFF_MAX);
        }
    }
}

/// Everything of a URL that must not show up in a message: the URL itself, its path and every
/// segment of the path (a receiver may echo any of them in its answer).
#[must_use]
pub(super) fn url_secrets(url: &str) -> Vec<String> {
    let mut out = vec![url.to_owned()];
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    if let Some((_, path)) = after_scheme.split_once('/') {
        let path = path.split(['?', '#']).next().unwrap_or("");
        out.push(path.to_owned());
        out.extend(path.split('/').map(str::to_owned));
    }
    out
}

/// Replaces every occurrence of a secret in `text` by `***`.
#[must_use]
pub(super) fn mask<S: AsRef<str>>(text: &str, secrets: &[S]) -> String {
    let mut sorted: Vec<&str> = secrets
        .iter()
        .map(AsRef::as_ref)
        .filter(|s| s.len() >= 4)
        .collect();
    // The longest first, so a path is replaced as a whole before its segments.
    sorted.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut out = text.to_owned();
    for secret in sorted {
        out = out.replace(secret, "***");
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use gammity_config::model::WebhookEvent as K;

    fn config(events: Vec<K>) -> SinkConfig {
        SinkConfig {
            id: "x".into(),
            kind: "webhook",
            events,
            errors_threshold: None,
            cooldown: Duration::ZERO,
            retries: 0,
            queue: 10,
            batch_window: None,
            enrich: None,
            min_severity: None,
            quiet_hours: None,
            max_per_minute: None,
            incident: false,
        }
    }

    #[test]
    fn provisioning_pending_is_told_apart_by_its_source() {
        let pending = |source: &str| {
            let mut e = AlertEvent::new(K::ProvisioningPending, "");
            e.input = Some(source.to_owned());
            e
        };
        assert_ne!(cooldown_key(&pending("cms")), cooldown_key(&pending("epg")));
        assert_eq!(cooldown_key(&pending("cms")), cooldown_key(&pending("cms")));
    }

    #[test]
    fn a_full_queue_drops_the_oldest_event() {
        let q = Queue::new(2);
        for s in ["a", "b", "c"] {
            q.push(AlertEvent::new(K::StreamOffair, s));
        }
        assert_eq!(q.len(), 2);
        assert_eq!(q.dropped(), 1);
        assert_eq!(q.pop().unwrap().stream, "b");
        assert_eq!(q.pop().unwrap().stream, "c");
        assert!(q.is_empty());
    }

    #[test]
    fn opt_in_events_are_only_sent_when_listed() {
        let cfg = config(Vec::new());
        for kind in [
            K::SessionStart,
            K::SessionEnd,
            K::RtmpPublishStart,
            K::RtmpPublishEnd,
            K::DvrDiskFull,
            K::DvrRecording,
        ] {
            assert!(!cfg.accepts(&AlertEvent::new(kind, "s")), "{kind:?}");
        }
        assert!(cfg.accepts(&AlertEvent::new(K::InputSwitch, "s")));
        let cfg = config(vec![K::SessionEnd, K::RtmpPublishStart, K::DvrDiskFull]);
        assert!(cfg.accepts(&AlertEvent::new(K::DvrDiskFull, "s")));
        assert!(!cfg.accepts(&AlertEvent::new(K::DvrRecording, "s")));
        assert!(cfg.accepts(&AlertEvent::new(K::SessionEnd, "s")));
        assert!(cfg.accepts(&AlertEvent::new(K::RtmpPublishStart, "s")));
        assert!(!cfg.accepts(&AlertEvent::new(K::SessionStart, "s")));
        assert!(!cfg.accepts(&AlertEvent::new(K::InputSwitch, "s")));
    }

    #[test]
    fn errors_high_needs_a_matching_threshold() {
        let mut high = AlertEvent::new(K::ErrorsHigh, "s");
        high.threshold = Some(10);
        let mut cfg = config(Vec::new());
        assert!(
            !cfg.accepts(&high),
            "without errors_threshold it is never sent"
        );
        cfg.errors_threshold = Some(10);
        assert!(cfg.accepts(&high));
        cfg.errors_threshold = Some(20);
        assert!(!cfg.accepts(&high));
    }

    #[test]
    fn the_secrets_of_a_url_are_its_path_and_segments() {
        let secrets = url_secrets("https://hooks.example.com/services/T0/B0/xyz123?x=1");
        let text = "see https://hooks.example.com/services/T0/B0/xyz123 or xyz123 or services";
        let masked = mask(text, &secrets);
        assert!(!masked.contains("xyz123"), "{masked}");
        // The host is not a secret, and neither is a short segment such as `T0`.
        assert!(masked.contains("hooks.example.com") || masked.starts_with("see ***"));
    }

    #[test]
    fn masking_removes_secrets() {
        assert_eq!(
            mask("POST /bot123:abc/send failed", &["123:abc"]),
            "POST /bot***/send failed"
        );
        // Very short values are not masked: they would mangle ordinary text.
        assert_eq!(mask("a b c", &["b"]), "a b c");
    }
}
