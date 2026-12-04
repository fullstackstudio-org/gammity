//! Threshold alert rules (`monitoring.rules`): a measured value that stays on the wrong side
//! of a threshold for `for_s` seconds raises a `rule_firing` alert, and a `rule_resolved`
//! alert follows when it has been good again for `clear_s` seconds.
//!
//! The work is split so that the interesting part needs no engine to test:
//!
//! * [`Engine`] is a state machine per rule and subject (a stream, an adapter or the server).
//!   It is fed [`Measurement`]s and the current time as a number, never reads a clock, and
//!   returns the alerts to publish.
//! * [`measure_streams`] and friends turn the state of the running system into
//!   measurements.
//! * [`run`] samples every few seconds and publishes the alerts on the [`AlertBus`].

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use gammity_config::Config;
use gammity_config::model::{
    AlertRule, AlertSeverity, RuleMetric, RuleOp, RuleScope, WebhookEvent,
};
use tokio_util::sync::CancellationToken;

use super::events::{AlertBus, AlertEvent, now_ms};
use crate::ApiState;
use crate::dto::{AdapterRunState, StreamRow, StreamState};

/// How often the rules are evaluated.
const POLL: Duration = Duration::from_secs(2);

/// One measured value.
#[derive(Debug, Clone, PartialEq)]
pub struct Measurement {
    /// What was measured.
    pub metric: RuleMetric,
    /// The stream or adapter it is about; empty for the server.
    pub subject: String,
    /// The tags of the stream (rules can be limited to tags).
    pub tags: Vec<String>,
    /// The value. A yes/no metric is 1.0 for yes and 0.0 for no.
    pub value: f64,
    /// A word about the value for the message, for example the input a stream plays from.
    pub note: Option<String>,
}

impl Measurement {
    /// A measurement without tags and note.
    #[must_use]
    pub fn new(metric: RuleMetric, subject: &str, value: f64) -> Self {
        Self {
            metric,
            subject: subject.to_owned(),
            tags: Vec::new(),
            value,
            note: None,
        }
    }

    /// The same measurement with the tags of the stream.
    #[must_use]
    pub fn tagged(mut self, tags: &[String]) -> Self {
        self.tags = tags.to_vec();
        self
    }

    /// The same measurement with a note.
    #[must_use]
    pub fn noted(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }
}

/// Where a subject is in its life.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    /// Nothing wrong.
    Ok,
    /// Wrong since this moment (Unix ms), not long enough yet.
    Pending(u64),
    /// Alert raised.
    Firing {
        /// When the alert was raised (ms).
        since: u64,
        /// When it was last sent (ms), for `repeat_s`.
        notified: u64,
        /// Since when the value has been good again, while it is.
        clear_since: Option<u64>,
    },
}

/// What is needed to resolve an alert whose rule or subject is gone.
#[derive(Debug, Clone)]
struct Firing {
    rule: String,
    rule_name: String,
    metric: RuleMetric,
    severity: AlertSeverity,
    targets: Vec<String>,
    notify_resolved: bool,
    subject: String,
    last_text: String,
}

#[derive(Debug, Clone)]
struct State {
    phase: Phase,
    firing: Option<Firing>,
}

/// The state of all rules.
#[derive(Debug, Default)]
pub struct Engine {
    states: HashMap<(String, String), State>,
}

/// An alert that is raised now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Raised {
    /// The rule id.
    pub rule: String,
    /// The stream or adapter; empty for the server.
    pub subject: String,
    /// Since when, Unix milliseconds.
    pub since_ms: u64,
    /// What is wrong, in words.
    pub reason: String,
}

/// How a value reads in a message: `1500 kbit/s`, `0.82x`, `12 %`.
fn show(metric: RuleMetric, value: f64) -> String {
    let n = if value.fract().abs() < 0.05 {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
    };
    match metric {
        RuleMetric::InputBitrateKbps | RuleMetric::OutputBitrateKbps => format!("{n} kbit/s"),
        RuleMetric::CcErrorsPerMin => format!("{n} continuity errors per minute"),
        RuleMetric::Viewers => format!("{n} viewers"),
        RuleMetric::TranscoderSpeed => format!("{n}x real time"),
        RuleMetric::OutputsDown => format!("{n} outputs not running"),
        RuleMetric::DiskFreePercent => format!("{n} % free"),
        RuleMetric::DvrDiskFreeGb => format!("{n} GB free"),
        RuleMetric::AdapterSnrDb => format!("{n} dB"),
        RuleMetric::OnBackupInput | RuleMetric::Scrambled | RuleMetric::AdapterNoLock => n,
    }
}

/// What the metric is, in words.
fn subject_words(metric: RuleMetric) -> &'static str {
    match metric {
        RuleMetric::InputBitrateKbps => "Input bit rate",
        RuleMetric::OutputBitrateKbps => "Output bit rate",
        RuleMetric::CcErrorsPerMin => "Continuity errors",
        RuleMetric::Viewers => "Viewers",
        RuleMetric::TranscoderSpeed => "Transcoder speed",
        RuleMetric::OnBackupInput => "Stream plays from a backup input",
        RuleMetric::Scrambled => "Scrambled packets are not descrambled",
        RuleMetric::OutputsDown => "Outputs down",
        RuleMetric::DiskFreePercent => "Free disk space (data directory)",
        RuleMetric::DvrDiskFreeGb => "Free disk space (DVR)",
        RuleMetric::AdapterNoLock => "Adapter has no lock",
        RuleMetric::AdapterSnrDb => "Signal to noise ratio",
    }
}

/// Why a rule fires, in words.
fn problem_text(rule: &AlertRule, m: &Measurement) -> String {
    let mut text = if rule.metric.is_condition() {
        subject_words(rule.metric).to_owned()
    } else {
        let side = match rule.op {
            RuleOp::Below => "below",
            RuleOp::Above => "above",
        };
        format!(
            "{}: {} is {side} {} ",
            subject_words(rule.metric),
            show(rule.metric, m.value),
            show(rule.metric, rule.threshold.unwrap_or(0.0))
        )
        .trim_end()
        .to_owned()
    };
    if let Some(note) = &m.note {
        text.push_str(&format!(" ({note})"));
    }
    if rule.for_s > 0 {
        text.push_str(&format!(" for {} s", rule.for_s));
    }
    text
}

/// Whether `m` is on the wrong side of `rule`.
fn is_bad(rule: &AlertRule, m: &Measurement) -> bool {
    if rule.metric.is_condition() {
        return m.value >= 0.5;
    }
    let t = rule.threshold.unwrap_or(0.0);
    match rule.op {
        RuleOp::Below => m.value < t,
        RuleOp::Above => m.value > t,
    }
}

/// Whether the rule applies to the measurement: the stream or adapter ids and the tags.
fn in_scope(rule: &AlertRule, m: &Measurement) -> bool {
    if rule.metric.scope() != RuleScope::System {
        if !rule.streams.is_empty() && !rule.streams.contains(&m.subject) {
            return false;
        }
        if !rule.tags.is_empty() && !rule.tags.iter().any(|t| m.tags.contains(t)) {
            return false;
        }
    }
    true
}

impl Engine {
    /// An engine that has seen nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The alerts that are raised now, oldest first.
    #[must_use]
    pub fn raised(&self) -> Vec<Raised> {
        let mut out: Vec<Raised> = self
            .states
            .iter()
            .filter_map(|((rule, subject), s)| match (&s.phase, &s.firing) {
                (Phase::Firing { since, .. }, Some(f)) => Some(Raised {
                    rule: rule.clone(),
                    subject: subject.clone(),
                    since_ms: *since,
                    reason: f.last_text.clone(),
                }),
                _ => None,
            })
            .collect();
        out.sort_by(|a, b| {
            (a.since_ms, &a.rule, &a.subject).cmp(&(b.since_ms, &b.rule, &b.subject))
        });
        out
    }

    /// The alerts that are currently raised: `(rule, subject)`.
    #[must_use]
    pub fn firing(&self) -> Vec<(String, String)> {
        let mut out: Vec<_> = self
            .states
            .iter()
            .filter(|(_, s)| matches!(s.phase, Phase::Firing { .. }))
            .map(|(k, _)| k.clone())
            .collect();
        out.sort();
        out
    }

    /// Looks at `measurements` at `now_ms` (Unix milliseconds) and returns the alerts that
    /// follow. A subject that was not measured this time counts as gone: its pending problem
    /// is forgotten and its raised alert is resolved.
    pub fn evaluate(
        &mut self,
        now_ms: u64,
        rules: &[AlertRule],
        measurements: &[Measurement],
    ) -> Vec<AlertEvent> {
        let mut out = Vec::new();
        let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
        for rule in rules.iter().filter(|r| r.enabled) {
            for m in measurements
                .iter()
                .filter(|m| m.metric == rule.metric && in_scope(rule, m))
            {
                let key = (rule.id.clone(), m.subject.clone());
                seen.insert(key.clone());
                let state = self.states.entry(key).or_insert(State {
                    phase: Phase::Ok,
                    firing: None,
                });
                step(state, rule, m, now_ms, &mut out);
            }
        }
        // Whatever was not measured now: the stream or the rule is gone.
        let gone: Vec<(String, String)> = self
            .states
            .keys()
            .filter(|k| !seen.contains(*k))
            .cloned()
            .collect();
        for key in gone {
            if let Some(state) = self.states.remove(&key)
                && let Some(f) = state.firing
                && f.notify_resolved
            {
                out.push(resolved_event(
                    &f,
                    now_ms,
                    "no longer measured (the stream, adapter or rule is gone or off)",
                    None,
                ));
            }
        }
        out
    }
}

/// The scope of an alert event: streams have a stream, adapters an input, the server neither.
fn scope(event: &mut AlertEvent, metric: RuleMetric, subject: &str) {
    match metric.scope() {
        RuleScope::Stream => event.stream = subject.to_owned(),
        RuleScope::Adapter => event.input = Some(subject.to_owned()),
        RuleScope::System => {}
    }
}

fn firing_event(rule: &AlertRule, m: &Measurement, now_ms: u64, repeat: bool) -> AlertEvent {
    let mut e = AlertEvent::new(WebhookEvent::RuleFiring, "");
    e.at_ms = now_ms;
    scope(&mut e, rule.metric, &m.subject);
    e.rule = Some(rule.id.clone());
    e.rule_name = Some(rule.label().to_owned());
    e.severity = Some(rule.severity);
    e.targets.clone_from(&rule.exporters);
    let mut reason = problem_text(rule, m);
    if repeat {
        reason.push_str(" (still)");
    }
    e.reason = Some(reason);
    if !rule.metric.is_condition() {
        e.value = Some(round(m.value));
    }
    e
}

fn resolved_event(f: &Firing, now_ms: u64, why: &str, value: Option<f64>) -> AlertEvent {
    let mut e = AlertEvent::new(WebhookEvent::RuleResolved, "");
    e.at_ms = now_ms;
    scope(&mut e, f.metric, &f.subject);
    e.rule = Some(f.rule.clone());
    e.rule_name = Some(f.rule_name.clone());
    e.severity = Some(f.severity);
    e.targets.clone_from(&f.targets);
    e.reason = Some(format!("{}: {why}", f.last_text));
    e.value = value.map(round);
    e
}

fn round(v: f64) -> u64 {
    // Truncation is what is meant: the value is shown rounded to a whole number.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let n = v.max(0.0).round() as u64;
    n
}

fn step(state: &mut State, rule: &AlertRule, m: &Measurement, now: u64, out: &mut Vec<AlertEvent>) {
    let bad = is_bad(rule, m);
    let for_ms = u64::from(rule.for_s) * 1000;
    let clear_ms = u64::from(rule.clear_s) * 1000;
    let repeat_ms = u64::from(rule.repeat_s) * 1000;
    let fire = |state: &mut State, out: &mut Vec<AlertEvent>, since: u64| {
        out.push(firing_event(rule, m, now, false));
        state.phase = Phase::Firing {
            since,
            notified: now,
            clear_since: None,
        };
        state.firing = Some(Firing {
            rule: rule.id.clone(),
            rule_name: rule.label().to_owned(),
            metric: rule.metric,
            severity: rule.severity,
            targets: rule.exporters.clone(),
            notify_resolved: rule.notify_resolved,
            subject: m.subject.clone(),
            last_text: problem_text(rule, m),
        });
    };
    match state.phase.clone() {
        Phase::Ok => {
            if bad {
                if for_ms == 0 {
                    fire(state, out, now);
                } else {
                    state.phase = Phase::Pending(now);
                }
            }
        }
        Phase::Pending(since) => {
            if !bad {
                state.phase = Phase::Ok;
            } else if now.saturating_sub(since) >= for_ms {
                fire(state, out, since);
            }
        }
        Phase::Firing {
            since,
            notified,
            clear_since,
        } => {
            if bad {
                let mut notified = notified;
                if repeat_ms > 0 && now.saturating_sub(notified) >= repeat_ms {
                    out.push(firing_event(rule, m, now, true));
                    notified = now;
                }
                if let Some(f) = state.firing.as_mut() {
                    f.last_text = problem_text(rule, m);
                }
                state.phase = Phase::Firing {
                    since,
                    notified,
                    clear_since: None,
                };
            } else {
                let clear = clear_since.unwrap_or(now);
                if now.saturating_sub(clear) >= clear_ms {
                    if let Some(f) = state.firing.take()
                        && f.notify_resolved
                    {
                        let shown = if rule.metric.is_condition() {
                            "back to normal".to_owned()
                        } else {
                            format!("back to normal at {}", show(rule.metric, m.value))
                        };
                        out.push(resolved_event(&f, now, &shown, Some(m.value)));
                    }
                    state.phase = Phase::Ok;
                } else {
                    state.phase = Phase::Firing {
                        since,
                        notified,
                        clear_since: Some(clear),
                    };
                }
            }
        }
    }
}

/// The measurements of the stream metrics. Only streams that deliver are measured for the
/// metrics about the signal (a stream that is off air has its own alert); the number of
/// viewers is measured for every enabled stream.
#[must_use]
pub fn measure_streams(
    rows: &[StreamRow],
    config: &Config,
    metrics: &BTreeSet<RuleMetric>,
) -> Vec<Measurement> {
    let mut out = Vec::new();
    for row in rows.iter().filter(|r| r.enabled) {
        let onair = row.status == StreamState::Onair;
        let mut add = |metric: RuleMetric, value: f64, note: Option<String>| {
            if metrics.contains(&metric) {
                let mut m = Measurement::new(metric, &row.id, value).tagged(&row.tags);
                m.note = note;
                out.push(m);
            }
        };
        add(RuleMetric::Viewers, f64::from(row.sessions), None);
        if !onair {
            continue;
        }
        // Bits per second to kbit/s: the precision of a float is far beyond what is shown.
        #[allow(clippy::cast_precision_loss)]
        {
            add(
                RuleMetric::InputBitrateKbps,
                row.input_bitrate_bps as f64 / 1000.0,
                None,
            );
            add(
                RuleMetric::OutputBitrateKbps,
                row.bitrate_bps as f64 / 1000.0,
                None,
            );
            add(RuleMetric::CcErrorsPerMin, row.cc_errors_1m as f64, None);
        }
        add(
            RuleMetric::Scrambled,
            f64::from(u8::from(row.scrambled)),
            None,
        );
        add(
            RuleMetric::OutputsDown,
            f64::from(row.outputs_total.saturating_sub(row.outputs_running)),
            None,
        );
        if let Some(speed) = row
            .transcode
            .as_ref()
            .filter(|t| t.state == "running")
            .and_then(|t| t.speed)
        {
            add(RuleMetric::TranscoderSpeed, speed, None);
        }
        if let Some(active) = &row.active_input
            && let Some(stream) = config.streams.iter().find(|s| s.id == row.id)
            && stream.inputs.len() > 1
        {
            let first = stream.inputs.first().map(|i| i.id());
            let on_backup = first.is_some_and(|f| f != active.id);
            add(
                RuleMetric::OnBackupInput,
                f64::from(u8::from(on_backup)),
                on_backup.then(|| format!("input {}", active.id)),
            );
        }
    }
    out
}

/// The measurements of the DVB adapters.
#[must_use]
pub fn measure_adapters(
    rows: &[crate::dto::AdapterRow],
    metrics: &BTreeSet<RuleMetric>,
) -> Vec<Measurement> {
    let mut out = Vec::new();
    for row in rows.iter().filter(|r| r.enabled) {
        let state = row.status.state;
        if metrics.contains(&RuleMetric::AdapterNoLock)
            && !matches!(
                state,
                AdapterRunState::Locked | AdapterRunState::Disabled | AdapterRunState::Scanning
            )
        {
            out.push(
                Measurement::new(RuleMetric::AdapterNoLock, &row.id, 1.0).noted(
                    row.status
                        .error
                        .clone()
                        .unwrap_or_else(|| format!("{state:?}").to_lowercase()),
                ),
            );
        } else if metrics.contains(&RuleMetric::AdapterNoLock) {
            out.push(Measurement::new(RuleMetric::AdapterNoLock, &row.id, 0.0));
        }
        if metrics.contains(&RuleMetric::AdapterSnrDb)
            && state == AdapterRunState::Locked
            && let Some(snr) = row.status.signal.as_ref().and_then(|s| s.snr_db)
        {
            out.push(Measurement::new(RuleMetric::AdapterSnrDb, &row.id, snr));
        }
    }
    out
}

/// The measurements about the server: the free space of the disks.
fn measure_system(
    api: &ApiState,
    config: &Config,
    metrics: &BTreeSet<RuleMetric>,
) -> Vec<Measurement> {
    let mut out = Vec::new();
    if metrics.contains(&RuleMetric::DiskFreePercent) {
        let dir = gammity_config::data_dir(config, api.config().path());
        if let Some((total, free)) = crate::sys::disk_usage(&dir)
            && total > 0
        {
            #[allow(clippy::cast_precision_loss)]
            let percent = free as f64 * 100.0 / total as f64;
            out.push(Measurement::new(RuleMetric::DiskFreePercent, "", percent));
        }
    }
    if metrics.contains(&RuleMetric::DvrDiskFreeGb)
        && let Some(free) = api
            .dvr()
            .and_then(gammity_dvr::DvrHandle::get)
            .and_then(|m| m.disk_free_bytes())
    {
        #[allow(clippy::cast_precision_loss)]
        let gb = free as f64 / f64::from(1u32 << 30);
        out.push(Measurement::new(RuleMetric::DvrDiskFreeGb, "", gb));
    }
    out
}

/// Evaluates the rules of the running config every few seconds until `cancel` fires and
/// publishes their alerts on `bus`. The rules are read again on every round, so a reload
/// needs no restart.
pub(super) async fn run(api: ApiState, bus: AlertBus, cancel: CancellationToken) {
    let mut engine = Engine::new();
    let mut tick = tokio::time::interval(POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            _ = tick.tick() => {}
        }
        let config = api.config().config();
        let rules = &config.monitoring.rules;
        if rules.is_empty() && engine.states.is_empty() {
            api.monitoring().set_raised(Vec::new());
            continue;
        }
        let metrics: BTreeSet<RuleMetric> = rules
            .iter()
            .filter(|r| r.enabled)
            .map(|r| r.metric)
            .collect();
        let mut measurements = Vec::new();
        if metrics.iter().any(|m| m.scope() == RuleScope::Stream) {
            measurements.extend(measure_streams(&api.hub().rows(), &config, &metrics));
        }
        if metrics.iter().any(|m| m.scope() == RuleScope::Adapter)
            && let Some(hub) = api.adapters()
        {
            measurements.extend(measure_adapters(&hub.rows(), &metrics));
        }
        if metrics.iter().any(|m| m.scope() == RuleScope::System) {
            measurements.extend(measure_system(&api, &config, &metrics));
        }
        for event in engine.evaluate(now_ms(), rules, &measurements) {
            tracing::info!(
                rule = event.rule.as_deref().unwrap_or(""),
                stream = %event.stream,
                event = event.event_name(),
                "alert rule: {}",
                event.reason.as_deref().unwrap_or("")
            );
            bus.publish(event);
        }
        api.monitoring().set_raised(engine.raised());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rule(value: serde_json::Value) -> AlertRule {
        serde_json::from_value(value).unwrap()
    }

    fn bitrate_rule() -> AlertRule {
        rule(json!({
            "id": "low", "name": "Low bit rate", "metric": "input_bitrate_kbps", "op": "below",
            "threshold": 1500, "for_s": 30, "clear_s": 10, "severity": "critical"
        }))
    }

    fn m(subject: &str, value: f64) -> Measurement {
        Measurement::new(RuleMetric::InputBitrateKbps, subject, value)
    }

    #[test]
    fn a_problem_must_last_for_s_before_it_fires() {
        let rules = [bitrate_rule()];
        let mut e = Engine::new();
        assert!(e.evaluate(0, &rules, &[m("news", 800.0)]).is_empty());
        assert!(e.evaluate(29_000, &rules, &[m("news", 800.0)]).is_empty());
        let fired = e.evaluate(30_000, &rules, &[m("news", 700.0)]);
        assert_eq!(fired.len(), 1);
        let f = &fired[0];
        assert_eq!(f.kind, WebhookEvent::RuleFiring);
        assert_eq!(f.stream, "news");
        assert_eq!(f.rule.as_deref(), Some("low"));
        assert_eq!(f.severity, Some(AlertSeverity::Critical));
        assert_eq!(f.value, Some(700));
        assert_eq!(
            f.reason.as_deref(),
            Some("Input bit rate: 700 kbit/s is below 1500 kbit/s for 30 s")
        );
        // It is raised once, not on every look.
        assert!(e.evaluate(32_000, &rules, &[m("news", 700.0)]).is_empty());
        assert_eq!(e.firing(), vec![("low".to_owned(), "news".to_owned())]);
    }

    #[test]
    fn a_blip_shorter_than_for_s_never_fires() {
        let rules = [bitrate_rule()];
        let mut e = Engine::new();
        e.evaluate(0, &rules, &[m("news", 800.0)]);
        e.evaluate(10_000, &rules, &[m("news", 5000.0)]);
        // The clock starts over.
        assert!(e.evaluate(35_000, &rules, &[m("news", 800.0)]).is_empty());
        assert!(e.evaluate(64_000, &rules, &[m("news", 800.0)]).is_empty());
        assert_eq!(e.evaluate(65_000, &rules, &[m("news", 800.0)]).len(), 1);
    }

    #[test]
    fn it_resolves_after_clear_s_and_flapping_does_not_resolve() {
        let rules = [bitrate_rule()];
        let mut e = Engine::new();
        e.evaluate(0, &rules, &[m("news", 800.0)]);
        e.evaluate(30_000, &rules, &[m("news", 800.0)]);
        // Good for 5 s, bad again: still the same alert.
        assert!(e.evaluate(40_000, &rules, &[m("news", 3000.0)]).is_empty());
        assert!(e.evaluate(45_000, &rules, &[m("news", 800.0)]).is_empty());
        assert!(e.evaluate(50_000, &rules, &[m("news", 3000.0)]).is_empty());
        let resolved = e.evaluate(60_000, &rules, &[m("news", 3200.0)]);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].kind, WebhookEvent::RuleResolved);
        assert_eq!(resolved[0].severity, Some(AlertSeverity::Critical));
        assert!(
            resolved[0]
                .reason
                .as_deref()
                .unwrap()
                .contains("back to normal at 3200 kbit/s")
        );
        assert!(e.firing().is_empty());
    }

    #[test]
    fn subjects_are_independent_and_scoped_by_stream_and_tag() {
        let mut r = bitrate_rule();
        r.for_s = 0;
        r.tags = vec!["hd".into()];
        let rules = [r];
        let mut e = Engine::new();
        let hd = m("a", 100.0).tagged(&["hd".to_owned()]);
        let sd = m("b", 100.0).tagged(&["sd".to_owned()]);
        let fired = e.evaluate(0, &rules, &[hd, sd]);
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].stream, "a");
        let mut r = bitrate_rule();
        r.for_s = 0;
        r.streams = vec!["b".into()];
        let mut e = Engine::new();
        let fired = e.evaluate(0, &[r], &[m("a", 1.0), m("b", 1.0)]);
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].stream, "b");
    }

    #[test]
    fn repeat_sends_the_alert_again_while_it_lasts() {
        let mut r = bitrate_rule();
        r.for_s = 0;
        r.repeat_s = 60;
        let rules = [r];
        let mut e = Engine::new();
        assert_eq!(e.evaluate(0, &rules, &[m("a", 1.0)]).len(), 1);
        assert!(e.evaluate(59_000, &rules, &[m("a", 1.0)]).is_empty());
        let again = e.evaluate(60_000, &rules, &[m("a", 1.0)]);
        assert_eq!(again.len(), 1);
        assert!(again[0].reason.as_deref().unwrap().ends_with("(still)"));
        assert!(e.evaluate(61_000, &rules, &[m("a", 1.0)]).is_empty());
    }

    #[test]
    fn above_and_conditions() {
        let r = rule(
            json!({ "id": "cc", "metric": "cc_errors_per_min", "op": "above", "threshold": 10, "for_s": 0 }),
        );
        let mut e = Engine::new();
        let cc = |v| Measurement::new(RuleMetric::CcErrorsPerMin, "a", v);
        assert!(
            e.evaluate(0, std::slice::from_ref(&r), &[cc(10.0)])
                .is_empty()
        );
        assert_eq!(
            e.evaluate(1000, std::slice::from_ref(&r), &[cc(11.0)])
                .len(),
            1
        );

        let r = rule(json!({ "id": "backup", "metric": "on_backup_input", "for_s": 300 }));
        let mut e = Engine::new();
        let on = Measurement::new(RuleMetric::OnBackupInput, "a", 1.0).noted("input b");
        e.evaluate(0, std::slice::from_ref(&r), std::slice::from_ref(&on));
        let fired = e.evaluate(300_000, std::slice::from_ref(&r), std::slice::from_ref(&on));
        assert_eq!(
            fired[0].reason.as_deref(),
            Some("Stream plays from a backup input (input b) for 300 s")
        );
        assert_eq!(fired[0].value, None);
    }

    #[test]
    fn a_vanished_subject_or_rule_resolves_its_alert() {
        let mut r = bitrate_rule();
        r.for_s = 0;
        let rules = [r];
        let mut e = Engine::new();
        e.evaluate(0, &rules, &[m("a", 1.0)]);
        let gone = e.evaluate(5000, &rules, &[]);
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].kind, WebhookEvent::RuleResolved);
        assert!(
            gone[0]
                .reason
                .as_deref()
                .unwrap()
                .contains("no longer measured")
        );
        // A rule that is switched off resolves too.
        let mut e = Engine::new();
        e.evaluate(0, &rules, &[m("a", 1.0)]);
        let mut off = rules[0].clone();
        off.enabled = false;
        let gone = e.evaluate(5000, &[off], &[m("a", 1.0)]);
        assert_eq!(gone.len(), 1);
        assert!(e.firing().is_empty());
    }

    #[test]
    fn notify_resolved_false_stays_quiet_and_exporters_become_targets() {
        let mut r = bitrate_rule();
        r.for_s = 0;
        r.clear_s = 0;
        r.notify_resolved = false;
        r.exporters = vec!["pager".into()];
        let rules = [r];
        let mut e = Engine::new();
        let fired = e.evaluate(0, &rules, &[m("a", 1.0)]);
        assert_eq!(fired[0].targets, vec!["pager".to_owned()]);
        assert!(e.evaluate(1000, &rules, &[m("a", 9999.0)]).is_empty());
        assert!(e.firing().is_empty());
    }

    #[test]
    fn system_and_adapter_rules_have_no_stream() {
        let r = rule(
            json!({ "id": "disk", "metric": "disk_free_percent", "threshold": 10, "for_s": 0 }),
        );
        let mut e = Engine::new();
        let fired = e.evaluate(
            0,
            &[r],
            &[Measurement::new(RuleMetric::DiskFreePercent, "", 4.0)],
        );
        assert_eq!(fired[0].stream, "");
        assert_eq!(fired[0].input, None);
        assert_eq!(
            fired[0].reason.as_deref(),
            Some("Free disk space (data directory): 4 % free is below 10 % free")
        );
        let r = rule(json!({ "id": "lock", "metric": "adapter_no_lock", "for_s": 0 }));
        let mut e = Engine::new();
        let fired = e.evaluate(
            0,
            &[r],
            &[Measurement::new(RuleMetric::AdapterNoLock, "sat1", 1.0)],
        );
        assert_eq!(fired[0].stream, "");
        assert_eq!(fired[0].input.as_deref(), Some("sat1"));
    }

    fn row(value: &serde_json::Value) -> StreamRow {
        let mut base = json!({
            "id": "news", "name": "News", "tags": ["hd"], "enabled": true, "status": "onair",
            "inputs_total": 2, "inputs_up": 2, "outputs_total": 3, "outputs_running": 2,
            "bitrate_bps": 4_000_000, "input_bitrate_bps": 3_900_000, "cc_errors": 0,
            "cc_errors_1m": 7, "scrambled": true, "subtitles": false, "sessions": 12,
            "restarts": 0, "active_input": { "id": "b", "kind": "udp" }
        });
        for (k, v) in value.as_object().unwrap() {
            base[k] = v.clone();
        }
        serde_json::from_value(base).unwrap()
    }

    fn config() -> Config {
        serde_json::from_value(json!({
            "version": 1,
            "streams": [{
                "id": "news",
                "inputs": [
                    { "id": "a", "type": "udp", "address": "239.1.1.1", "port": 5000 },
                    { "id": "b", "type": "udp", "address": "239.1.1.2", "port": 5000 }
                ],
                "outputs": [{ "id": "o", "type": "http_ts" }]
            }]
        }))
        .unwrap()
    }

    #[test]
    fn stream_measurements_come_from_the_rows() {
        let all: BTreeSet<RuleMetric> = RuleMetric::ALL.into_iter().collect();
        let ms = measure_streams(&[row(&json!({}))], &config(), &all);
        let get = |metric| ms.iter().find(|m| m.metric == metric).map(|m| m.value);
        assert_eq!(get(RuleMetric::InputBitrateKbps), Some(3900.0));
        assert_eq!(get(RuleMetric::OutputBitrateKbps), Some(4000.0));
        assert_eq!(get(RuleMetric::CcErrorsPerMin), Some(7.0));
        assert_eq!(get(RuleMetric::Viewers), Some(12.0));
        assert_eq!(get(RuleMetric::Scrambled), Some(1.0));
        assert_eq!(get(RuleMetric::OutputsDown), Some(1.0));
        // The stream plays from `b`, the second input.
        assert_eq!(get(RuleMetric::OnBackupInput), Some(1.0));
        assert_eq!(get(RuleMetric::TranscoderSpeed), None);
        assert!(ms.iter().all(|m| m.tags == vec!["hd".to_owned()]));
    }

    #[test]
    fn a_stream_that_is_off_air_is_only_measured_for_viewers() {
        let all: BTreeSet<RuleMetric> = RuleMetric::ALL.into_iter().collect();
        let ms = measure_streams(&[row(&json!({ "status": "error" }))], &config(), &all);
        assert_eq!(ms.len(), 1);
        assert_eq!(ms[0].metric, RuleMetric::Viewers);
        let ms = measure_streams(&[row(&json!({ "enabled": false }))], &config(), &all);
        assert!(ms.is_empty());
    }

    #[test]
    fn a_stream_on_its_first_input_is_not_on_backup() {
        let only: BTreeSet<RuleMetric> = [RuleMetric::OnBackupInput].into();
        let ms = measure_streams(
            &[row(
                &json!({ "active_input": { "id": "a", "kind": "udp" } }),
            )],
            &config(),
            &only,
        );
        assert_eq!(ms[0].value, 0.0);
    }
}
