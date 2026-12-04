//! The alert event pipeline (AD-43): one producer turns what happens in the engine into
//! [`AlertEvent`]s on an [`AlertBus`], and every alert exporter (webhook, Slack, Telegram,
//! e-mail) is a sink that listens to the bus.
//!
//! Events come from three places: the failover event bus (`input_switch`, `input_down`,
//! `input_up`, `all_failed`, the quality events and the RTMP publish events), a once-a-second
//! look at the stream states (`stream_onair`, `stream_offair`), the error counters
//! (`errors_high`) and the ETSI TR 101 290 reports (`tr101290_p1`..`p3`), and the starts and
//! ends of client sessions. The producer never waits for
//! a sink: a sink that cannot keep up misses events on its own receiver.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gammity_config::model::{AlertSeverity, WebhookEvent};
use gammity_config::{ChangeSource, ConfigEvent};
use gammity_core::StreamEventKind;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

use super::rfc3339_utc;
use crate::ApiState;
use crate::dto::StreamState;
use crate::inline_facade::Facade;
use crate::session_stats::SessionEvent;
use crate::session_stats::record::parse_rfc3339;
use gammity_config::inline::{SOURCE, TRANSCODE};

/// How often the stream states are looked at.
const POLL: Duration = Duration::from_secs(1);
/// Events a sink can lag behind before it starts missing them.
const BUS_CAPACITY: usize = 1024;

/// One event to deliver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertEvent {
    /// What happened.
    pub kind: WebhookEvent,
    /// The stream. For a stream that is transcoded inline this is the stream, never one of
    /// its internal parts (AD-75).
    pub stream: String,
    /// Only for a stream that is transcoded inline: the part the event is about, `source`, a
    /// rendition id or `transcode`.
    pub part: Option<String>,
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
    /// For `errors_high`: the threshold that was crossed; only the exporters with this
    /// `errors_threshold` get the event.
    pub threshold: Option<u32>,
    /// A message that tests an exporter; it never comes from the engine.
    pub test: bool,
    /// The delivery id the webhook exporter sends (`X-Gammity-Delivery`): set by each sink when
    /// it queues the event, so every retry of one event carries the same id. Not part of any
    /// body.
    pub delivery: Option<String>,
    /// The fields an `alert.enrich` hook added (already checked and cleaned); `None` without
    /// enrichment. Set by the sink of an exporter with `enrich`, never by a producer.
    pub extra: Option<BTreeMap<String, Value>>,
    /// The alert rule that raised a `rule_firing` or `rule_resolved` event.
    pub rule: Option<String>,
    /// The name of that rule for people.
    pub rule_name: Option<String>,
    /// How serious the event is when that is not the kind's own (rules choose theirs).
    pub severity: Option<AlertSeverity>,
    /// Deliver only through these exporters (ids), whatever their `events` list says; empty:
    /// every exporter that wants the event.
    pub targets: Vec<String>,
}

impl AlertEvent {
    /// An event of `kind` for `stream`, stamped with the current time.
    #[must_use]
    pub fn new(kind: WebhookEvent, stream: &str) -> Self {
        Self {
            kind,
            stream: stream.to_owned(),
            part: None,
            at_ms: now_ms(),
            input: None,
            from: None,
            reason: None,
            value: None,
            session: None,
            threshold: None,
            test: false,
            delivery: None,
            extra: None,
            rule: None,
            rule_name: None,
            severity: None,
            targets: Vec::new(),
        }
    }

    /// How serious the event is: the rule's severity, or what the kind says. The event that
    /// ends a problem counts as the problem it ends, so a filter on severity never keeps the
    /// start of a problem and drops its end.
    #[must_use]
    pub fn severity(&self) -> AlertSeverity {
        self.severity.unwrap_or_else(|| {
            self.kind
                .resolves()
                .map_or_else(|| self.kind.severity(), WebhookEvent::severity)
        })
    }

    /// Whether the event ends a problem that an earlier event started.
    #[must_use]
    pub fn is_resolution(&self) -> bool {
        !self.test && self.kind.resolves().is_some()
    }

    /// The key that ties the events of one problem together: the event that starts it and
    /// the one that ends it share it. PagerDuty and Opsgenie use it to open and close the
    /// same incident.
    #[must_use]
    pub fn dedup_key(&self, host: Option<&str>) -> String {
        let kind = match self.kind.resolves() {
            Some(started) => started,
            None if self.kind == WebhookEvent::AllFailed => WebhookEvent::StreamOffair,
            None => self.kind,
        };
        let mut key = String::from("gammity");
        for part in [
            host,
            Some(kind.as_str()),
            self.rule.as_deref(),
            Some(self.stream.as_str()),
            self.input.as_deref().filter(|_| self.keyed_by_input()),
        ]
        .into_iter()
        .flatten()
        .filter(|p| !p.is_empty())
        {
            key.push('/');
            key.push_str(part);
        }
        if self.test {
            key.push_str("/test");
        }
        key.chars().take(250).collect()
    }

    /// Whether the input (an adapter, a node, a listener) tells two problems of one stream
    /// apart: the input events and the events without a stream.
    fn keyed_by_input(&self) -> bool {
        self.stream.is_empty()
            || matches!(
                self.kind,
                WebhookEvent::InputDown
                    | WebhookEvent::InputUp
                    | WebhookEvent::TranscoderDown
                    | WebhookEvent::TranscoderUp
                    | WebhookEvent::SoftcamFailover
                    | WebhookEvent::SoftcamRecovered
            )
    }

    /// The message that `POST /monitoring/exporters/{id}/test` sends: clearly marked as a
    /// test, for no stream.
    #[must_use]
    pub fn test_message() -> Self {
        let mut e = Self::new(WebhookEvent::InputSwitch, "");
        e.test = true;
        e.reason = Some(
            "This is a test message from the gammity dashboard. Nothing is wrong; no action is needed."
                .to_owned(),
        );
        e
    }

    /// The name of the event as receivers see it: the kind, or `test`.
    #[must_use]
    pub fn event_name(&self) -> &'static str {
        if self.test {
            "test"
        } else {
            self.kind.as_str()
        }
    }

    /// The posted JSON of the webhook exporter.
    #[must_use]
    pub fn to_json(&self, host: Option<&str>) -> Value {
        let mut v = json!({
            "source": "gammity",
            "version": env!("CARGO_PKG_VERSION"),
            "event": self.event_name(),
            "stream": self.stream,
            "time_ms": self.at_ms,
            "time": rfc3339_utc(UNIX_EPOCH + Duration::from_millis(self.at_ms)),
        });
        let o = v.as_object_mut();
        if let Some(o) = o {
            if let Some(h) = host {
                o.insert("host".into(), json!(h));
            }
            if let Some(x) = &self.part {
                o.insert("part".into(), json!(x));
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
            if let Some(x) = &self.rule {
                o.insert("rule".into(), json!(x));
                o.insert("severity".into(), json!(self.severity().as_str()));
            }
            if self.test {
                o.insert("test".into(), json!(true));
            }
            // Only an enriched event has it, so the body of every other event is unchanged.
            if let Some(extra) = self.extra.as_ref().filter(|x| !x.is_empty()) {
                o.insert("extra".into(), json!(extra));
            }
        }
        // Receivers have always seen the keys sorted; keep the payload byte for byte.
        gammity_config::document::sort_keys(&mut v);
        v
    }
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The broadcast of alert events. Cheap to clone; clones share the channel.
#[derive(Debug, Clone)]
pub struct AlertBus {
    tx: broadcast::Sender<Arc<AlertEvent>>,
    thresholds: Arc<watch::Sender<BTreeSet<u32>>>,
}

impl Default for AlertBus {
    fn default() -> Self {
        Self::new()
    }
}

impl AlertBus {
    /// A bus without listeners.
    #[must_use]
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(BUS_CAPACITY);
        let (thresholds, _) = watch::channel(BTreeSet::new());
        Self {
            tx,
            thresholds: Arc::new(thresholds),
        }
    }

    /// A receiver of the events published from now on.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<AlertEvent>> {
        self.tx.subscribe()
    }

    /// Publishes an event; dropped when nobody listens.
    pub fn publish(&self, event: AlertEvent) {
        let _ = self.tx.send(Arc::new(event));
    }

    /// Number of listeners.
    #[must_use]
    pub fn receivers(&self) -> usize {
        self.tx.receiver_count()
    }

    /// Sets the `errors_threshold`s the exporters ask for: the producer raises `errors_high`
    /// once per threshold.
    pub fn set_thresholds(&self, thresholds: BTreeSet<u32>) {
        self.thresholds.send_if_modified(|current| {
            if *current == thresholds {
                false
            } else {
                *current = thresholds;
                true
            }
        });
    }
}

/// Runs the producer until `cancel` fires: failover and quality events, stream state changes
/// and session events, published on `bus`.
pub(super) async fn produce(api: ApiState, bus: AlertBus, cancel: CancellationToken) {
    tokio::join!(
        bus_events(&api, &bus, &cancel),
        state_events(&api, &bus, &cancel),
        session_events(&api, &bus, &cancel),
        config_events(&api, &bus, &cancel)
    );
}

/// Publishes `config_changed` for every change of the config written by the store (through
/// the API or the dashboard, a restore, shared cluster config) that changed something:
/// `input` is the new short revision, `reason` the origin and the actor of the version it
/// saved. Never any config content. Edits of the file itself are not announced.
async fn config_events(api: &ApiState, bus: &AlertBus, cancel: &CancellationToken) {
    let mut rx = api.config().subscribe();
    loop {
        let event = tokio::select! {
            () = cancel.cancelled() => return,
            e = rx.recv() => e,
        };
        let revision = match event {
            Ok(ConfigEvent::Changed {
                revision,
                diff,
                source: ChangeSource::Api,
            }) if !diff.is_empty() => revision.short().to_owned(),
            Ok(_) | Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return,
        };
        let history = api.config().history();
        let short = revision.clone();
        let version = tokio::task::spawn_blocking(move || history.find(&short))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten();
        let reason = match version {
            Some(v) => match v.actor {
                Some(actor) => format!("{} by {actor}", v.source.as_str()),
                None => v.source.as_str().to_owned(),
            },
            None => "api".to_owned(),
        };
        let mut e = AlertEvent::new(WebhookEvent::ConfigChanged, "");
        e.input = Some(revision);
        e.reason = Some(reason);
        bus.publish(e);
    }
}

/// Publishes the starts and ends of client sessions.
async fn session_events(api: &ApiState, bus: &AlertBus, cancel: &CancellationToken) {
    let mut rx = api.session_stats().subscribe();
    loop {
        let event = tokio::select! {
            () = cancel.cancelled() => return,
            e = rx.recv() => e,
        };
        match event {
            Ok(SessionEvent::Started(s)) => {
                let mut ev = AlertEvent::new(WebhookEvent::SessionStart, &s.stream);
                ev.at_ms = u64::try_from(s.started_at_ms).unwrap_or(0);
                ev.part.clone_from(&s.rendition);
                let mut session = json!({
                    "id": s.id,
                    "output": s.output,
                    "protocol": s.protocol,
                    "user": s.user,
                    "ip": s.ip,
                    "started_at": s.started_at,
                });
                if let (Some(rendition), Some(o)) = (&s.rendition, session.as_object_mut()) {
                    o.insert("rendition".into(), json!(rendition));
                }
                if let (Some(client), Some(o)) = (&s.client, session.as_object_mut()) {
                    o.insert("client".into(), json!(client));
                }
                if let (Some(claimed), Some(o)) = (&s.client_claimed, session.as_object_mut()) {
                    o.insert("client_claimed".into(), json!(claimed));
                }
                if let (Some(app), Some(o)) = (&s.client_app, session.as_object_mut()) {
                    o.insert("client_app".into(), json!(app));
                }
                ev.session = Some(session);
                bus.publish(ev);
            }
            Ok(SessionEvent::Ended(r)) => {
                let mut ev = AlertEvent::new(WebhookEvent::SessionEnd, &r.stream);
                ev.at_ms = parse_rfc3339(&r.ended_at)
                    .and_then(|ms| u64::try_from(ms).ok())
                    .unwrap_or_else(now_ms);
                ev.reason = Some(r.end_reason.clone());
                ev.part.clone_from(&r.rendition);
                ev.session = serde_json::to_value(&*r).ok();
                bus.publish(ev);
            }
            Err(RecvError::Lagged(n)) => {
                tracing::warn!(missed = n, "alerts missed session events");
            }
            Err(RecvError::Closed) => return,
        }
    }
}

/// Publishes the failover, quality and RTMP events of the stream event bus.
async fn bus_events(api: &ApiState, bus: &AlertBus, cancel: &CancellationToken) {
    let mut rx = api.runtime().events().subscribe();
    loop {
        let event = tokio::select! {
            () = cancel.cancelled() => return,
            e = rx.recv() => e,
        };
        let e = match event {
            Ok(e) => e,
            Err(RecvError::Lagged(n)) => {
                tracing::warn!(missed = n, "alerts missed failover events");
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
            StreamEventKind::RtmpPublishStart => WebhookEvent::RtmpPublishStart,
            StreamEventKind::RtmpPublishEnd => WebhookEvent::RtmpPublishEnd,
            StreamEventKind::DvrDiskFull => WebhookEvent::DvrDiskFull,
            StreamEventKind::DvrRecording => WebhookEvent::DvrRecording,
            StreamEventKind::TranscoderDown => WebhookEvent::TranscoderDown,
            StreamEventKind::TranscoderUp => WebhookEvent::TranscoderUp,
            StreamEventKind::TranscoderSlow => WebhookEvent::TranscoderSlow,
            StreamEventKind::GpuDegraded => WebhookEvent::GpuDegraded,
            StreamEventKind::LinkPeerRefused => WebhookEvent::LinkPeerRefused,
            StreamEventKind::ClusterControllerChanged => WebhookEvent::ClusterControllerChanged,
            StreamEventKind::ClusterConfigOutOfSync => WebhookEvent::ClusterConfigOutOfSync,
            StreamEventKind::ClusterJobUnplaced => WebhookEvent::ClusterJobUnplaced,
            StreamEventKind::ClusterJobMoved => WebhookEvent::ClusterJobMoved,
            StreamEventKind::ClusterNodeDown => WebhookEvent::ClusterNodeDown,
            StreamEventKind::StandbyActive => WebhookEvent::StandbyActive,
            StreamEventKind::StandbyPassive => WebhookEvent::StandbyPassive,
            StreamEventKind::InputStalled => WebhookEvent::InputStalled,
            StreamEventKind::MirrorDown => WebhookEvent::MirrorDown,
            StreamEventKind::BufferUnderrun => WebhookEvent::BufferUnderrun,
            StreamEventKind::SoftcamFailover => WebhookEvent::SoftcamFailover,
            StreamEventKind::SoftcamRecovered => WebhookEvent::SoftcamRecovered,
            StreamEventKind::DvrSyncLag => WebhookEvent::DvrSyncLag,
            StreamEventKind::TlsCertExpiring => WebhookEvent::TlsCertExpiring,
            StreamEventKind::ListenerFailed => WebhookEvent::ListenerFailed,
            StreamEventKind::AlignLost => WebhookEvent::AlignLost,
            StreamEventKind::AlignRestored => WebhookEvent::AlignRestored,
            StreamEventKind::AlignRetarget => WebhookEvent::AlignRetarget,
            StreamEventKind::Stopped | StreamEventKind::Manual => continue,
        };
        let mut ev = AlertEvent::new(kind, e.stream.as_str());
        ev.at_ms = e.at_ms;
        ev.input = e.input;
        ev.from = e.from;
        ev.reason = Some(e.reason);
        // A stream that is transcoded inline is one stream to the operator: the event is of
        // the stream, with the part it is about (AD-75). The one resolver of the facade does
        // the mapping, on the effective config of this moment.
        if let Some(scope) = Facade::of(api).event_scope(&ev.stream, ev.input.as_deref()) {
            // The generated input of a rendition is nobody's to be alerted about: the
            // transcoder's events and the state of the stream say what happened.
            if scope.internal {
                continue;
            }
            ev.stream = scope.stream;
            ev.part = Some(scope.part);
            if scope.drop_input {
                ev.input = None;
            }
        }
        bus.publish(ev);
    }
}

/// The part of a stream that is transcoded inline that keeps it off air: its source part
/// (no input) or its transcoder; `None` for any other stream. The row of the stream already
/// carries the reason in words (`StreamRow::issue`); this is the part for the event.
fn failing_part(api: &ApiState, row: &crate::dto::StreamRow) -> Option<String> {
    let facade = Facade::of(api);
    let inline = facade.inline(&row.id)?;
    let source_up = api
        .hub()
        .row(&inline.source)
        .is_some_and(|r| r.status == StreamState::Onair);
    failing_part_of(source_up, row.transcode.as_ref().map(|t| t.state.as_str()))
}

/// [`failing_part`] from what it reads: whether the source part delivers, and the state of
/// the transcoder (`running`, `backoff`, ...).
pub(super) fn failing_part_of(source_up: bool, transcoder: Option<&str>) -> Option<String> {
    if !source_up {
        return Some(SOURCE.to_owned());
    }
    transcoder
        .filter(|state| *state != "running")
        .map(|_| TRANSCODE.to_owned())
}

/// The `stream_onair` or `stream_offair` event of `row` when its state changed since the
/// last look (`onair` holds the last known state per stream; the first look only records
/// it). Only a stream that is delivering or failing changes state; a stream that is starting,
/// turned off or idle (on demand) keeps its last state.
///
/// The rows are the ones the operator sees: a stream that is transcoded inline is one row,
/// so one alert per stream, never one per part. `part` says which part keeps it off air.
pub(super) fn onair_event(
    api: &ApiState,
    onair: &mut HashMap<String, bool>,
    row: &crate::dto::StreamRow,
) -> Option<AlertEvent> {
    let now = match row.status {
        StreamState::Onair => true,
        StreamState::Error => false,
        _ => return None,
    };
    let before = onair.insert(row.id.clone(), now)?;
    if before == now {
        return None;
    }
    let kind = if now {
        WebhookEvent::StreamOnair
    } else {
        WebhookEvent::StreamOffair
    };
    let mut ev = AlertEvent::new(kind, &row.id);
    ev.reason = row.issue.clone();
    if !now {
        ev.part = failing_part(api, row);
    }
    Some(ev)
}

/// Per stream, side (`None` = outgoing) and priority: whether the TR 101 290 errors of the
/// last minute were at or over the threshold at the last look.
pub(super) type Tr101290High = HashMap<(String, Option<String>, u8), bool>;

/// The `tr101290_p1`..`p3` events of one side of a stream: one when the errors of a
/// priority over the last minute reach its threshold, none again until they fell below it.
pub(super) fn tr101290_events(
    alerts: &gammity_config::model::Tr101290Alerts,
    stream: &str,
    input: Option<&str>,
    report: &gammity_core::analyzer::tr101290::Tr101290Snapshot,
    high: &mut Tr101290High,
) -> Vec<AlertEvent> {
    let mut events = Vec::new();
    for (priority, kind) in [
        (1u8, WebhookEvent::Tr101290P1),
        (2, WebhookEvent::Tr101290P2),
        (3, WebhookEvent::Tr101290P3),
    ] {
        let key = (stream.to_owned(), input.map(str::to_owned), priority);
        let limit = alerts.threshold(priority);
        if limit == 0 {
            high.remove(&key);
            continue;
        }
        let n = report.priority_last_1m(priority);
        let is_high = n >= u64::from(limit);
        let was_high = high.insert(key, is_high).unwrap_or(false);
        if is_high && !was_high {
            let names: Vec<String> = report
                .indicators
                .iter()
                .filter(|i| i.indicator.priority() == priority && i.last_1m > 0)
                .map(|i| format!("{} {}", i.indicator.name(), i.last_1m))
                .collect();
            let mut ev = AlertEvent::new(kind, stream);
            ev.input = input.map(str::to_owned);
            ev.value = Some(n);
            ev.threshold = Some(limit);
            ev.reason = Some(format!(
                "{n} TR 101 290 priority {priority} errors in the last minute (threshold {limit}): {}",
                names.join(", ")
            ));
            events.push(ev);
        }
    }
    events
}

/// Watches the stream states and error counters and publishes the changes.
async fn state_events(api: &ApiState, bus: &AlertBus, cancel: &CancellationToken) {
    // The last known state; the first look only records it.
    let mut onair: HashMap<String, bool> = HashMap::new();
    let mut tr_high: Tr101290High = HashMap::new();
    // Per threshold: whether a stream's errors were at or over it.
    let mut high: HashMap<u32, HashMap<String, bool>> = HashMap::new();
    let thresholds = bus.thresholds.subscribe();
    let mut tick = tokio::time::interval(POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            _ = tick.tick() => {}
        }
        let wanted: BTreeSet<u32> = thresholds.borrow().clone();
        high.retain(|t, _| wanted.contains(t));
        let rows = api.hub().rows();
        onair.retain(|id, _| rows.iter().any(|r| &r.id == id));
        for states in high.values_mut() {
            states.retain(|id, _| rows.iter().any(|r| &r.id == id));
        }
        let alerts = api.config().effective().monitoring.tr101290;
        let mut sides_seen: Vec<(String, Option<String>)> = Vec::new();
        for row in &rows {
            if let Some(ev) = onair_event(api, &mut onair, row) {
                bus.publish(ev);
            }
            for (input, handle) in api.hub().analyzer_sides(&row.id) {
                if let Some(report) = handle.tr101290() {
                    for ev in
                        tr101290_events(&alerts, &row.id, input.as_deref(), &report, &mut tr_high)
                    {
                        bus.publish(ev);
                    }
                }
                sides_seen.push((row.id.clone(), input));
            }
            for &limit in &wanted {
                let is_high = row.cc_errors_1m >= u64::from(limit);
                let was_high = high
                    .entry(limit)
                    .or_default()
                    .insert(row.id.clone(), is_high)
                    .unwrap_or(false);
                if is_high && !was_high {
                    let mut ev = AlertEvent::new(WebhookEvent::ErrorsHigh, &row.id);
                    ev.value = Some(row.cc_errors_1m);
                    ev.threshold = Some(limit);
                    ev.reason = Some(format!(
                        "{} continuity errors in the last minute (threshold {limit})",
                        row.cc_errors_1m
                    ));
                    bus.publish(ev);
                }
            }
        }
        // Sides that stopped (an input that went away) start over when they come back.
        tr_high.retain(|(stream, input, _), _| {
            sides_seen.iter().any(|(s, i)| s == stream && i == input)
        });
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_posted_json_has_the_documented_fields() {
        let mut e = AlertEvent::new(WebhookEvent::InputSwitch, "news");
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
        assert!(v.get("test").is_none());
    }

    #[test]
    fn a_test_message_is_marked_in_the_json() {
        let v = AlertEvent::test_message().to_json(None);
        assert_eq!(v["event"], "test");
        assert_eq!(v["test"], true);
        assert_eq!(v["stream"], "");
    }

    #[tokio::test]
    async fn the_bus_reaches_every_subscriber_and_ignores_the_absence_of_any() {
        let bus = AlertBus::new();
        bus.publish(AlertEvent::new(WebhookEvent::InputUp, "lost"));
        let mut a = bus.subscribe();
        let mut b = bus.subscribe();
        assert_eq!(bus.receivers(), 2);
        bus.publish(AlertEvent::new(WebhookEvent::InputUp, "news"));
        assert_eq!(a.recv().await.unwrap().stream, "news");
        assert_eq!(b.recv().await.unwrap().stream, "news");
    }

    #[test]
    fn tr101290_alerts_fire_once_per_crossing_and_p3_is_off_by_default() {
        use gammity_core::analyzer::tr101290::{
            Indicator, IndicatorSnapshot, IndicatorStatus, Tr101290Snapshot,
        };
        let report = |cc: u64, nit: u64| Tr101290Snapshot {
            indicators: Indicator::ALL
                .iter()
                .map(|&indicator| IndicatorSnapshot {
                    indicator,
                    status: IndicatorStatus::Ok,
                    count: 0,
                    first_unix_ms: None,
                    last_unix_ms: None,
                    last_1m: match indicator {
                        Indicator::ContinuityCountError => cc,
                        Indicator::NitActualError => nit,
                        _ => 0,
                    },
                    last_15m: 0,
                    last_1h: 0,
                })
                .collect(),
            ..Tr101290Snapshot::default()
        };
        let alerts = gammity_config::model::Tr101290Alerts::default();
        let mut high = Tr101290High::new();
        let ev = tr101290_events(&alerts, "news", Some("main"), &report(3, 50), &mut high);
        assert_eq!(ev.len(), 1, "P1 only: P3 is off by default");
        assert_eq!(ev[0].kind, WebhookEvent::Tr101290P1);
        assert_eq!(ev[0].input.as_deref(), Some("main"));
        assert_eq!(ev[0].value, Some(3));
        assert!(
            ev[0]
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("Continuity_count_error 3"))
        );
        assert!(
            tr101290_events(&alerts, "news", Some("main"), &report(5, 0), &mut high).is_empty()
        );
        assert!(
            tr101290_events(&alerts, "news", Some("main"), &report(0, 0), &mut high).is_empty()
        );
        assert_eq!(
            tr101290_events(&alerts, "news", Some("main"), &report(1, 0), &mut high).len(),
            1,
            "again after it fell below"
        );
        let p3 = gammity_config::model::Tr101290Alerts {
            p3_threshold: 10,
            ..alerts
        };
        let ev = tr101290_events(&p3, "news", None, &report(0, 50), &mut high);
        assert_eq!(
            ev.iter().map(|e| e.kind).collect::<Vec<_>>(),
            [WebhookEvent::Tr101290P3]
        );
    }

    #[test]
    fn thresholds_only_notify_when_they_change() {
        let bus = AlertBus::new();
        let mut rx = bus.thresholds.subscribe();
        bus.set_thresholds(BTreeSet::from([10, 50]));
        assert!(rx.has_changed().unwrap());
        rx.mark_unchanged();
        bus.set_thresholds(BTreeSet::from([10, 50]));
        assert!(!rx.has_changed().unwrap());
        assert_eq!(*rx.borrow(), BTreeSet::from([10, 50]));
    }
}
