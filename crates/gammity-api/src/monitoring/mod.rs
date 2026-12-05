//! Monitoring export: `monitoring.exporters[]` push metrics (InfluxDB, Zabbix) and route
//! alerts (webhook, Slack, Microsoft Teams, Telegram, e-mail, PagerDuty, Opsgenie) to other
//! systems.
//!
//! Every exporter is a task of its own that reads a [`crate::snapshot::Snapshot`] (a few
//! atomics and `/proc` files) or the alert bus, so it never touches the datapath. Their
//! queues are bounded (a slow receiver costs events, not memory) and every network call has
//! a timeout. The [`MonitoringManager`] follows the config: an exporter whose definition did
//! not change keeps running across reloads; changed, removed and disabled ones stop, new and
//! changed ones start.
//!
//! Alerts (AD-43) go through one pipeline: [`events`] turns what happens in the engine into
//! [`AlertEvent`]s on an [`AlertBus`], [`sink`] is the runner every alert exporter shares
//! (selection, severity, quiet hours, cooldown, bounded queue, rate limit, retries,
//! statistics) and `webhook`, `slack`, `teams`, `telegram`, `email`, `pagerduty` and `opsgenie`
//! only deliver. [`rules`] evaluates the threshold rules of `monitoring.rules` and publishes
//! their alerts on the same bus. [`template`] fills the `{{field}}` placeholders of the
//! messages.

mod email;
pub mod events;
mod influx;
mod opsgenie;
mod pagerduty;
mod post;
pub mod rules;
pub mod sink;
mod slack;
mod teams;
mod telegram;
pub mod template;
mod webhook;
mod zabbix;

#[cfg(test)]
mod alert_tests;
#[cfg(test)]
mod email_tests;
#[cfg(test)]
mod enrich_incident_tests;
#[cfg(test)]
mod enrich_tests;
#[cfg(test)]
mod inline_tests;
#[cfg(test)]
mod log_tests;
#[cfg(test)]
mod pipeline_tests;
#[cfg(test)]
mod testing;
#[cfg(test)]
mod testing_smtp;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gammity_config::model::{Exporter, WebhookEvent};
use tokio_util::sync::CancellationToken;

use crate::ApiState;
use crate::hooks::enrich::Enricher;
use sink::{Context, Delivery, DeliveryError, SinkConfig, SinkStats};

pub use events::{AlertBus, AlertEvent, AlertEvent as Event};
pub use influx::line_protocol;
pub use sink::{Queue, SinkSnapshot};
pub use zabbix::{items as zabbix_items, packet as zabbix_packet};

/// `2026-11-28T12:34:56.789Z` for a moment in time.
#[must_use]
pub fn rfc3339_utc(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs();
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        since.subsec_millis()
    )
}

/// Percent-encodes a query value.
fn pct(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// An HTTP client for exporters: a timeout, no redirects (they could carry credentials to
/// another host).
fn http_client(timeout: Duration) -> Result<reqwest::Client, String> {
    crate::auth::backend::install_crypto_provider();
    reqwest::Client::builder()
        .user_agent(gammity_core::USER_AGENT)
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("cannot build the HTTP client: {}", e.without_url()))
}

/// Logs a failure once when an exporter starts failing and a recovery once when it works
/// again, so an unreachable server does not fill the log every interval.
#[derive(Debug, Default)]
struct FailureLog {
    failing: bool,
}

impl FailureLog {
    fn failed(&mut self, id: &str, what: &str, error: &str) {
        if !self.failing {
            tracing::warn!(exporter = id, "{what} failed: {error}");
        } else {
            tracing::debug!(exporter = id, "{what} failed: {error}");
        }
        self.failing = true;
    }

    fn succeeded(&mut self, id: &str, what: &str) {
        if self.failing {
            tracing::info!(exporter = id, "{what} works again");
        }
        self.failing = false;
    }
}

/// What the status of an exporter is built from.
#[derive(Debug, Clone, Default)]
pub struct BoardEntry {
    /// The counters of an alert exporter; `None` for the exporters that push metrics.
    pub stats: Option<Arc<SinkStats>>,
    /// Why the exporter did not start (an unresolvable secret, a bad template).
    pub error: Option<String>,
}

/// The running exporters, for `GET /monitoring`. Cheap to clone; clones share the entries.
#[derive(Debug, Clone, Default)]
pub struct Board {
    entries: Arc<Mutex<BTreeMap<String, BoardEntry>>>,
    raised: Arc<Mutex<Vec<rules::Raised>>>,
}

impl Board {
    fn set(&self, id: &str, entry: BoardEntry) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_owned(), entry);
    }

    /// Replaces the list of raised rule alerts (the rule runner does, every round).
    pub(crate) fn set_raised(&self, raised: Vec<rules::Raised>) {
        *self.raised.lock().unwrap_or_else(PoisonError::into_inner) = raised;
    }

    /// The rule alerts that are raised now.
    #[must_use]
    pub fn raised(&self) -> Vec<rules::Raised> {
        self.raised
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn remove(&self, id: &str) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
    }

    /// The entry of a running exporter.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<BoardEntry> {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
    }
}

struct Running {
    config: Exporter,
    cancel: CancellationToken,
}

/// The delivery of an alert exporter.
#[derive(Debug)]
pub(crate) enum Alert {
    Webhook(webhook::Webhook),
    Slack(slack::Slack),
    Teams(teams::Teams),
    Telegram(telegram::Telegram),
    Email(email::Email),
    PagerDuty(pagerduty::PagerDuty),
    Opsgenie(opsgenie::Opsgenie),
}

impl Delivery for Alert {
    async fn deliver(&self, batch: &[AlertEvent]) -> Result<(), DeliveryError> {
        match self {
            Self::Webhook(d) => d.deliver(batch).await,
            Self::Slack(d) => d.deliver(batch).await,
            Self::Teams(d) => d.deliver(batch).await,
            Self::Telegram(d) => d.deliver(batch).await,
            Self::Email(d) => d.deliver(batch).await,
            Self::PagerDuty(d) => d.deliver(batch).await,
            Self::Opsgenie(d) => d.deliver(batch).await,
        }
    }
}

impl Alert {
    /// The sink settings and the delivery of an alert exporter; `None` for the exporters
    /// that push metrics.
    ///
    /// # Errors
    ///
    /// Why the exporter cannot start: a secret that does not resolve, a bad template.
    pub(crate) fn build(e: &Exporter, ctx: Context) -> Result<Option<(SinkConfig, Self)>, String> {
        let Some(routing) = e.alerts() else {
            return Ok(None);
        };
        let mut config = SinkConfig::new(e.id(), e.kind(), &routing);
        if routing.group_s > 0 {
            config = config.batching(Duration::from_secs(u64::from(routing.group_s)));
        }
        let delivery = match e {
            Exporter::Webhook(x) => Self::Webhook(webhook::Webhook::new(x, ctx)?),
            Exporter::Slack(x) => Self::Slack(slack::Slack::new(x, ctx)?),
            Exporter::Teams(x) => Self::Teams(teams::Teams::new(x, ctx)?),
            Exporter::Telegram(x) => Self::Telegram(telegram::Telegram::new(x, ctx)?),
            Exporter::Email(x) => {
                if routing.group_s == 0 {
                    config = config.batching(email::COMBINE_WINDOW);
                }
                Self::Email(email::Email::new(x, ctx)?)
            }
            Exporter::Pagerduty(x) => Self::PagerDuty(pagerduty::PagerDuty::new(x, ctx)?),
            Exporter::Opsgenie(x) => Self::Opsgenie(opsgenie::Opsgenie::new(x, ctx)?),
            Exporter::Influxdb(_) | Exporter::Zabbix(_) => return Ok(None),
        };
        Ok(Some((config, delivery)))
    }
}

/// What a test message to an exporter came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestOutcome {
    /// The receiver accepted the message.
    pub ok: bool,
    /// Why it did not.
    pub error: Option<String>,
    /// How long it took, in milliseconds.
    pub duration_ms: u64,
}

/// Why an exporter could not be tested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestError {
    /// No exporter has this id.
    Unknown,
    /// The exporter type pushes metrics; there is no message to send.
    NotAnAlert(&'static str),
    /// The exporter cannot be set up (an unresolvable secret, a bad template).
    Setup(String),
}

/// The context of the deliveries: the host name and the live config.
fn context(api: &ApiState) -> Context {
    let api = api.clone();
    Context::new(crate::sys::hostname(), move || api.config().config())
}

/// Sends one clearly marked test message through the exporter `id` of the running config, in
/// one attempt (no retries, nothing queued), and tells how it went.
///
/// # Errors
///
/// [`TestError`] when there is nothing to send a test message with.
pub async fn test_exporter(api: &ApiState, id: &str) -> Result<TestOutcome, TestError> {
    let config = api.config().config();
    let exporter = config
        .monitoring
        .exporters
        .iter()
        .find(|e| e.id() == id)
        .ok_or(TestError::Unknown)?;
    test_exporter_entry(api, exporter).await
}

/// [`test_exporter`] for an exporter that is not (necessarily) in the running config: the
/// candidate of a form that was not saved yet. Nothing is stored or queued.
///
/// # Errors
///
/// [`TestError`] when there is nothing to send a test message with.
pub async fn test_exporter_entry(
    api: &ApiState,
    exporter: &Exporter,
) -> Result<TestOutcome, TestError> {
    let timeout = exporter.alerts().map(|r| u64::from(r.timeout_s));
    let (_, delivery) = Alert::build(exporter, context(api))
        .map_err(TestError::Setup)?
        .ok_or_else(|| TestError::NotAnAlert(exporter.kind()))?;
    Ok(deliver_test(&delivery, timeout.unwrap_or(5)).await)
}

/// Delivers a test message with `delivery` within `timeout_s` seconds (per network step).
pub(crate) async fn deliver_test<D: Delivery>(delivery: &D, timeout_s: u64) -> TestOutcome {
    let started = Instant::now();
    let message = [AlertEvent::test_message()];
    // The deliveries bound their own network steps; this is the net under all of them.
    let budget = Duration::from_secs(timeout_s.max(1).saturating_mul(6));
    let result = tokio::time::timeout(budget, delivery.deliver(&message)).await;
    let error = match result {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e.message),
        Err(_) => Some(format!("no answer within {} s", budget.as_secs())),
    };
    TestOutcome {
        ok: error.is_none(),
        error,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

/// Starts, stops and replaces the exporters to match the config.
pub struct MonitoringManager {
    api: ApiState,
    cancel: CancellationToken,
    running: HashMap<String, Running>,
    bus: AlertBus,
    /// Ends the producer of alert events; set while an alert exporter runs.
    producer: Option<CancellationToken>,
}

impl std::fmt::Debug for MonitoringManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MonitoringManager")
            .field("exporters", &self.running.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl MonitoringManager {
    /// A manager whose exporters end when `cancel` fires.
    #[must_use]
    pub fn new(api: ApiState, cancel: CancellationToken) -> Self {
        Self {
            api,
            cancel,
            running: HashMap::new(),
            bus: AlertBus::new(),
            producer: None,
        }
    }

    /// The alert bus every alert exporter listens to (other producers publish on it too).
    #[must_use]
    pub fn bus(&self) -> &AlertBus {
        &self.bus
    }

    /// Ids of the running exporters.
    #[must_use]
    pub fn running(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.running.keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Brings the running exporters in line with `exporters`. Needs a tokio runtime.
    pub fn apply(&mut self, exporters: &[Exporter]) {
        let wanted: HashMap<&str, &Exporter> = exporters
            .iter()
            .filter(|e| e.enabled())
            .map(|e| (e.id(), e))
            .collect();
        let board = self.api.monitoring().clone();
        self.running.retain(|id, r| {
            let keep = wanted.get(id.as_str()).is_some_and(|w| **w == r.config);
            if !keep {
                tracing::info!(exporter = %id, "stopping exporter");
                r.cancel.cancel();
                board.remove(id);
            }
            keep
        });
        for e in exporters.iter().filter(|e| e.enabled()) {
            if self.running.contains_key(e.id()) {
                continue;
            }
            let cancel = self.cancel.child_token();
            tracing::info!(exporter = e.id(), kind = e.kind(), "starting exporter");
            let api = self.api.clone();
            let token = cancel.clone();
            let entry = match e.clone() {
                Exporter::Influxdb(cfg) => {
                    tokio::spawn(influx::run(cfg, api, token));
                    BoardEntry::default()
                }
                Exporter::Zabbix(cfg) => {
                    tokio::spawn(zabbix::run(cfg, api, token));
                    BoardEntry::default()
                }
                alert @ (Exporter::Webhook(_)
                | Exporter::Slack(_)
                | Exporter::Teams(_)
                | Exporter::Telegram(_)
                | Exporter::Email(_)
                | Exporter::Pagerduty(_)
                | Exporter::Opsgenie(_)) => self.start_alert(&alert, token),
            };
            board.set(e.id(), entry);
            self.running.insert(
                e.id().to_owned(),
                Running {
                    config: e.clone(),
                    cancel,
                },
            );
        }
        self.sync_producer(exporters);
    }

    /// Starts the sink of an alert exporter.
    fn start_alert(&self, exporter: &Exporter, cancel: CancellationToken) -> BoardEntry {
        let id = exporter.id().to_owned();
        match Alert::build(exporter, context(&self.api)) {
            Ok(Some((mut config, delivery))) => {
                if let Some(binding) = exporter.enrich() {
                    config = config.enriching(Enricher::for_exporter(
                        &self.api,
                        &id,
                        binding,
                        crate::sys::hostname(),
                    ));
                }
                let stats = Arc::new(SinkStats::default());
                tokio::spawn(sink::run(
                    config,
                    delivery,
                    self.bus.subscribe(),
                    Arc::clone(&stats),
                    cancel,
                ));
                BoardEntry {
                    stats: Some(stats),
                    error: None,
                }
            }
            Ok(None) => BoardEntry::default(),
            Err(e) => {
                tracing::error!(exporter = %id, "{e}; the exporter does not start");
                BoardEntry {
                    stats: None,
                    error: Some(e),
                }
            }
        }
    }

    /// Runs the event producer while an alert exporter is enabled, and tells it which
    /// `errors_high` thresholds are asked for.
    fn sync_producer(&mut self, exporters: &[Exporter]) {
        let mut thresholds = BTreeSet::new();
        let mut any = false;
        for e in exporters.iter().filter(|e| e.enabled()) {
            let Some(routing) = e.alerts() else {
                continue;
            };
            any = true;
            if let Some(t) = routing.errors_threshold
                && routing.wants(WebhookEvent::ErrorsHigh)
            {
                thresholds.insert(t);
            }
        }
        self.bus.set_thresholds(thresholds);
        match (&self.producer, any) {
            (None, true) => {
                let token = self.cancel.child_token();
                tokio::spawn(events::produce(
                    self.api.clone(),
                    self.bus.clone(),
                    token.clone(),
                ));
                tokio::spawn(rules::run(
                    self.api.clone(),
                    self.bus.clone(),
                    token.clone(),
                ));
                self.producer = Some(token);
            }
            (Some(token), false) => {
                token.cancel();
                self.producer = None;
            }
            _ => {}
        }
    }

    /// Stops every exporter.
    pub fn shutdown(&mut self) {
        for (id, r) in self.running.drain() {
            r.cancel.cancel();
            self.api.monitoring().remove(&id);
        }
        if let Some(token) = self.producer.take() {
            token.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_rfc3339() {
        assert_eq!(rfc3339_utc(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        let t = UNIX_EPOCH + Duration::from_millis(1_795_865_696_789);
        assert_eq!(rfc3339_utc(t), "2026-11-28T11:34:56.789Z");
        let t = UNIX_EPOCH + Duration::from_secs(1_709_164_800);
        assert_eq!(rfc3339_utc(t), "2024-02-29T00:00:00.000Z");
    }

    #[test]
    fn query_values_are_percent_encoded() {
        assert_eq!(pct("my org/ü"), "my%20org%2F%C3%BC");
        assert_eq!(pct("a-b_c.d~"), "a-b_c.d~");
    }
}
