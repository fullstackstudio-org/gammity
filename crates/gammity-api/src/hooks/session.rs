//! `session.events`: the viewer sessions of every stream, delivered to the `session_events`
//! endpoints through the notify class (AD-H21 of the hooks plan, rounds 2 and 3).
//!
//! [`SessionStats`](crate::session_stats::SessionStats) hands every session start and end to
//! [`SessionHooks`] from the observer callback, also when `settings.sessions.enabled` is off
//! and independent of the lossy broadcast channel of the exporters. Handing over is a read of
//! a cached target list and a [`NotifySender::try_send`] per matching endpoint: no await, no
//! I/O, no waiting. The events are the serialised `SessionStart` (at the start) and
//! `SessionRecord` (at an update and at the end), not a hand-written field list, so fields
//! added elsewhere ride along.
//!
//! A task keeps the target list in line with the config and, for endpoints with `update_s`,
//! walks the live sessions on that interval and emits `session.update`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use gammity_config::model::{Config, HookEndpoint, SessionHookEvent};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::notify::NotifySender;
use crate::ApiState;
use crate::dto::SessionRecord;
use crate::session_stats::{SessionStart, SessionStats};

/// One `session_events` endpoint as the session path sees it.
#[derive(Debug, Clone)]
struct Target {
    id: String,
    events: Vec<SessionHookEvent>,
    update_s: u32,
    streams: Vec<String>,
    sender: NotifySender,
}

impl Target {
    fn of(def: &HookEndpoint, sender: NotifySender) -> Option<Self> {
        let HookEndpoint::SessionEvents(e) = def else {
            return None;
        };
        Some(Self {
            id: e.id.clone(),
            events: e.effective_events(),
            update_s: e.update_s,
            streams: e.streams.clone(),
            sender,
        })
    }

    fn wants(&self, event: SessionHookEvent) -> bool {
        self.events.contains(&event)
    }

    /// Whether `stream` passes the `streams` filter: ids or `tag:<tag>`; empty is all.
    fn matches(&self, cfg: &Config, stream: &str) -> bool {
        self.streams.is_empty()
            || self.streams.iter().any(|f| match f.strip_prefix("tag:") {
                Some(tag) => cfg
                    .stream(stream)
                    .is_some_and(|s| s.tags.iter().any(|t| t == tag)),
                None => f == stream,
            })
    }
}

/// The `session_events` endpoints of the running config, as the session observer uses them.
#[derive(Debug, Default)]
pub struct SessionHooks {
    targets: ArcSwap<Vec<Target>>,
}

impl SessionHooks {
    /// Whether any endpoint wants `event`; the cheap check before an event is built.
    #[must_use]
    pub fn wants(&self, event: SessionHookEvent) -> bool {
        self.targets.load().iter().any(|t| t.wants(event))
    }

    /// A session started.
    pub fn started(&self, cfg: &Config, start: &SessionStart) {
        self.emit(cfg, SessionHookEvent::Start, &start.stream, || {
            serde_json::to_value(start)
        });
    }

    /// A session ended; `record` is its stored record.
    pub fn ended(&self, cfg: &Config, record: &SessionRecord) {
        self.emit(cfg, SessionHookEvent::End, &record.stream, || {
            serde_json::to_value(record)
        });
    }

    /// Builds the event once and queues it for every endpoint that wants it.
    fn emit(
        &self,
        cfg: &Config,
        event: SessionHookEvent,
        stream: &str,
        session: impl FnOnce() -> serde_json::Result<Value>,
    ) {
        let targets = self.targets.load();
        let mut wanted = targets
            .iter()
            .filter(|t| t.wants(event))
            .filter(|t| t.matches(cfg, stream))
            .peekable();
        if wanted.peek().is_none() {
            return;
        }
        let Ok(session) = session() else { return };
        let event = json!({ "event": event.event_name(), "session": session });
        for target in wanted {
            target.sender.try_send(event.clone());
        }
    }

    /// Rebuilds the targets from the config; `sender` gives the notify sender of an id.
    fn rebuild(&self, cfg: &Config, sender: impl Fn(&str) -> NotifySender) {
        let targets = cfg
            .hooks
            .endpoints
            .iter()
            .filter(|d| d.enabled())
            .filter_map(|d| Target::of(d, sender(d.id())))
            .collect();
        self.targets.store(Arc::new(targets));
    }

    /// Whether an endpoint of the config has no running delivery yet (so a rebuild is due).
    fn stale(&self, cfg: &Config) -> bool {
        let targets = self.targets.load();
        let wanted = cfg
            .hooks
            .endpoints
            .iter()
            .filter(|d| d.enabled() && matches!(d, HookEndpoint::SessionEvents(_)))
            .count();
        wanted != targets.len() || targets.iter().any(|t| !t.sender.is_active())
    }

    /// The ids of the targets that want a progress record now, per the clock of `due`.
    fn due(
        &self,
        due: &mut HashMap<String, Instant>,
        now: Instant,
        unit: Duration,
    ) -> HashSet<String> {
        let targets = self.targets.load();
        due.retain(|id, _| targets.iter().any(|t| &t.id == id));
        let mut ids = HashSet::new();
        for t in targets.iter() {
            if t.update_s == 0 || !t.wants(SessionHookEvent::Update) {
                continue;
            }
            let every = unit * t.update_s;
            let next = due.entry(t.id.clone()).or_insert(now + every);
            if now >= *next {
                *next = now + every;
                ids.insert(t.id.clone());
            }
        }
        ids
    }

    /// The due targets (ids in `due`) that get a progress record of a session of `stream` that
    /// is `age` old: those that want updates, whose interval it has lived and whose filter
    /// matches.
    fn progress_targets<'a>(
        targets: &'a [Target],
        due: &'a HashSet<String>,
        cfg: &'a Config,
        stream: &'a str,
        age: Duration,
        unit: Duration,
    ) -> impl Iterator<Item = &'a Target> + 'a {
        targets.iter().filter(move |t| {
            due.contains(&t.id)
                && t.update_s > 0
                && t.wants(SessionHookEvent::Update)
                && age >= unit * t.update_s
                && t.matches(cfg, stream)
        })
    }
}

/// Starts the delivery of session events to the `session_events` endpoints of the running
/// config.
pub fn start(state: &ApiState, cancel: CancellationToken) {
    start_scaled(state, cancel, Duration::from_secs(1));
}

/// [`start`] with `unit` as the length of one `update_s` second (tests shorten it).
#[doc(hidden)]
pub fn start_scaled(state: &ApiState, cancel: CancellationToken, unit: Duration) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let hooks = Arc::new(SessionHooks::default());
    state.session_stats().set_hooks(Arc::clone(&hooks));
    let state = state.clone();
    runtime.spawn(run(state, hooks, cancel, unit));
}

async fn run(state: ApiState, hooks: Arc<SessionHooks>, cancel: CancellationToken, unit: Duration) {
    let store = state.config().clone();
    let notify = Arc::clone(state.hook_notify());
    let mut events = store.subscribe();
    let rebuild = |hooks: &SessionHooks| {
        hooks.rebuild(&store.config(), |id| notify.sender(id));
    };
    rebuild(&hooks);
    let mut due: HashMap<String, Instant> = HashMap::new();
    let mut tick = tokio::time::interval(unit.min(Duration::from_secs(1)));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = cancel.cancelled() => break,
            event = events.recv() => {
                if matches!(event, Err(RecvError::Closed)) {
                    break;
                }
                rebuild(&hooks);
            }
            _ = tick.tick() => {
                // A delivery that was not up yet when the targets were built, or one that
                // was replaced: ask again.
                if hooks.stale(&store.config()) {
                    rebuild(&hooks);
                }
                let ids = hooks.due(&mut due, Instant::now(), unit);
                if !ids.is_empty() {
                    let stats = state.session_stats().clone();
                    let hooks = Arc::clone(&hooks);
                    let store = store.clone();
                    let registry = state.runtime().session_registry().clone();
                    // A walk over thousands of sessions stays off the async threads.
                    let _ = tokio::task::spawn_blocking(move || {
                        progress(&stats, &hooks, &ids, &store.config(), &registry, unit);
                    })
                    .await;
                }
            }
        }
    }
}

/// Emits `session.update` to the endpoints that are due (ids in `due`), for every live
/// session older than the endpoint's interval. An endpoint that is not due gets nothing, also
/// when its sessions are old enough.
fn progress(
    stats: &SessionStats,
    hooks: &SessionHooks,
    due: &HashSet<String>,
    cfg: &Config,
    registry: &gammity_core::SessionRegistry,
    unit: Duration,
) {
    let targets = hooks.targets.load();
    let shortest = targets
        .iter()
        .filter(|t| due.contains(&t.id) && t.update_s > 0 && t.wants(SessionHookEvent::Update))
        .map(|t| unit * t.update_s)
        .min();
    let Some(shortest) = shortest else { return };
    for snapshot in registry.snapshots() {
        if snapshot.age < shortest {
            continue;
        }
        let age = snapshot.age;
        let record = stats.progress_record(cfg, snapshot);
        let Ok(Value::Object(mut session)) = serde_json::to_value(&record) else {
            continue;
        };
        // A session in progress has no end reason; `ended_at` is the moment of the update.
        session.remove("end_reason");
        let event = json!({ "event": SessionHookEvent::Update.event_name(), "session": session });
        for t in SessionHooks::progress_targets(&targets, due, cfg, &record.stream, age, unit) {
            t.sender.try_send(event.clone());
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn hooks_of(cfg: &Config) -> SessionHooks {
        let hooks = SessionHooks::default();
        hooks.rebuild(cfg, |_| NotifySender::default());
        hooks
    }

    fn config() -> Config {
        serde_json::from_value(json!({
            "version": 1,
            "hooks": { "endpoints": [
                { "type": "session_events", "id": "minute", "url": "http://127.0.0.1:9/a",
                  "events": ["start", "update", "end"], "update_s": 60 },
                { "type": "session_events", "id": "hour", "url": "http://127.0.0.1:9/b",
                  "events": ["start", "update", "end"], "update_s": 3600 }
            ] }
        }))
        .unwrap()
    }

    fn ids<'a>(targets: impl Iterator<Item = &'a Target>) -> Vec<&'a str> {
        let mut v: Vec<&str> = targets.map(|t| t.id.as_str()).collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn progress_goes_only_to_the_endpoints_that_are_due() {
        let cfg = config();
        let hooks = hooks_of(&cfg);
        let unit = Duration::from_secs(1);
        let start = Instant::now();
        let mut clock = HashMap::new();
        // The first pass only starts the clocks.
        assert!(hooks.due(&mut clock, start, unit).is_empty());

        // A session two hours old: at 60 s only the 60 s endpoint is due, and only it gets the
        // record, although the session is older than the 3600 s interval too.
        let old = Duration::from_secs(7200);
        let targets = hooks.targets.load();
        for minute in 1..60u32 {
            let due = hooks.due(&mut clock, start + unit * (60 * minute), unit);
            assert_eq!(due, HashSet::from(["minute".to_owned()]), "minute {minute}");
            let to = SessionHooks::progress_targets(&targets, &due, &cfg, "news", old, unit);
            assert_eq!(ids(to), vec!["minute"], "minute {minute}");
        }
        // At 3600 s both are due.
        let due = hooks.due(&mut clock, start + unit * 3600, unit);
        let to = SessionHooks::progress_targets(&targets, &due, &cfg, "news", old, unit);
        assert_eq!(ids(to), vec!["hour", "minute"]);

        // A due endpoint still skips a session younger than its interval.
        let due = HashSet::from(["minute".to_owned(), "hour".to_owned()]);
        let young = Duration::from_secs(120);
        let to = SessionHooks::progress_targets(&targets, &due, &cfg, "news", young, unit);
        assert_eq!(ids(to), vec!["minute"]);
    }
}
