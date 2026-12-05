//! `input.select`: advice for the failover controller on which input of a stream to prefer or
//! avoid, asked in a background task per stream (`streams[].backup.select`, AD-H24 of the
//! hooks plan).
//!
//! One manager task follows the running config: a stream that carries the binding gets a task
//! of its own, started when the binding appears and stopped when it goes (a stream without the
//! binding has no task and costs nothing). The task of a stream asks its hook
//!
//! - at start (and again when the stream has been rebuilt),
//! - after every input health change or switch, debounced to at most one call per second,
//! - every `refresh_s` seconds (0: on events only).
//!
//! The answer (`{ "prefer": "<input>", "avoid": ["<input>"], "ttl_s": 300 }` or `{}`) is handed
//! to the failover controller through the [`BackupHandle`] as a [`Preference`] that lapses at
//! its TTL (default three times `refresh_s`, at most a day). Nothing waits for the hook: the
//! call runs in this task, never inside the controller or the stream task, and a hook that
//! fails, refuses, answers nonsense or stays silent changes nothing: the advice already given
//! lapses by itself and the automatic failover rules apply again. A manual selection and an ad
//! break outrank the advice inside the controller.
//!
//! What this module does not do: decide anything. It only translates between the hook and
//! [`BackupHandle::set_preference`].

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gammity_config::model::{HookEndpoint, InputSelect};
use gammity_core::stream::backup::Health;
use gammity_core::{
    BackupHandle, BackupStatus, Preference, StreamEvent, StreamEventKind, StreamId, StreamRuntime,
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::call::{CallOpts, DEFAULT_ANSWER_CAP, HookAnswer, SlotWait};
use crate::ApiState;

/// Debounce of the event triggers: one call per second at most.
const DEBOUNCE: Duration = Duration::from_secs(1);
/// Longest TTL of an advice, in seconds.
const MAX_TTL_S: u64 = 86_400;
/// Longest hook-supplied text (an input id of an answer) that appears in a message.
const MAX_TEXT: usize = 64;

/// What the status page shows of the `input.select` task of one stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SelectState {
    /// The stream.
    pub stream: String,
    /// The hook it asks.
    pub hook: String,
    /// When the hook was asked last, Unix milliseconds.
    pub last_asked_ms: Option<u64>,
    /// Why it was asked then: `start`, `health`, `switch` or `interval`.
    pub last_reason: Option<&'static str>,
    /// How the last question ended.
    pub outcome: Option<SelectOutcome>,
    /// What went wrong at the last question that failed (until a question succeeds), without
    /// URLs or bodies.
    pub error: Option<String>,
    /// The input the advice prefers, while an advice is in force.
    pub prefer: Option<String>,
    /// The inputs the advice avoids, while an advice is in force.
    pub avoid: Vec<String>,
    /// When the advice lapses, Unix milliseconds.
    pub until_ms: Option<u64>,
    /// Questions asked since the task started.
    pub asked: u64,
    /// Of those, the ones that gave no usable answer.
    pub failed: u64,
}

/// How a question to the hook ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectOutcome {
    /// The hook gave an advice (it is in force).
    Advice,
    /// The hook has no opinion (`{}`, `204`): no advice is in force.
    NoOpinion,
    /// No usable answer; the advice given earlier (if any) runs out by its TTL.
    Failed,
}

/// The state of every `input.select` task, for the status route. Lives in the hook set.
#[derive(Debug, Default)]
pub struct SelectStates {
    map: Mutex<BTreeMap<String, SelectState>>,
}

impl SelectStates {
    /// The tasks that run, ordered by stream id.
    #[must_use]
    pub fn snapshot(&self) -> Vec<SelectState> {
        self.lock().values().cloned().collect()
    }

    /// The state of one stream.
    #[must_use]
    pub fn get(&self, stream: &str) -> Option<SelectState> {
        self.lock().get(stream).cloned()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, SelectState>> {
        self.map.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn begin(&self, stream: &str, hook: &str) {
        let mut map = self.lock();
        let keep = map.get(stream).filter(|s| s.hook == hook).cloned();
        map.insert(
            stream.to_owned(),
            keep.unwrap_or_else(|| SelectState {
                stream: stream.to_owned(),
                hook: hook.to_owned(),
                last_asked_ms: None,
                last_reason: None,
                outcome: None,
                error: None,
                prefer: None,
                avoid: Vec::new(),
                until_ms: None,
                asked: 0,
                failed: 0,
            }),
        );
    }

    fn remove(&self, stream: &str) {
        self.lock().remove(stream);
    }

    fn update(&self, stream: &str, f: impl FnOnce(&mut SelectState)) {
        if let Some(state) = self.lock().get_mut(stream) {
            f(state);
        }
    }
}

/// Why the hook is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Reason {
    Interval,
    Health,
    Switch,
    Start,
}

impl Reason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Health => "health",
            Self::Switch => "switch",
            Self::Interval => "interval",
        }
    }
}

/// The binding of a stream as its task uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Binding {
    hook: String,
    params: BTreeMap<String, String>,
    refresh_s: u32,
}

impl Binding {
    fn of(select: &InputSelect) -> Self {
        Self {
            hook: select.hook.clone(),
            params: select.params.clone(),
            refresh_s: select.refresh_s,
        }
    }

    /// The source named in switch reasons and logs.
    fn source(&self) -> String {
        format!("hook {}", self.hook)
    }
}

/// A task that runs.
struct Running {
    binding: Binding,
    cancel: CancellationToken,
}

/// Starts the `input.select` tasks of the streams that carry the binding (and keeps them in
/// line with the config). Every task ends with `cancel`.
pub fn start(state: &ApiState, cancel: CancellationToken) {
    start_scaled(state, cancel, Duration::from_secs(1));
}

/// [`start`] with `unit` as the length of one `refresh_s` and `ttl_s` second (tests shorten
/// it). The one-second debounce stays real.
#[doc(hidden)]
pub fn start_scaled(state: &ApiState, cancel: CancellationToken, unit: Duration) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(manage(state.clone(), cancel, unit));
}

/// Keeps one task per bound stream.
async fn manage(state: ApiState, cancel: CancellationToken, unit: Duration) {
    let states = Arc::clone(state.hooks().select_states());
    let mut running: BTreeMap<String, Running> = BTreeMap::new();
    let mut tick = tokio::time::interval(DEBOUNCE);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = cancel.cancelled() => break,
            _ = tick.tick() => {}
        }
        let config = state.config().effective();
        let wanted: BTreeMap<String, Binding> = config
            .streams
            .iter()
            .filter(|s| s.enabled)
            .filter_map(|s| Some((s.id.clone(), Binding::of(s.backup.select.as_ref()?))))
            .collect();
        // A binding that went (or whose stream went): stop the task, and take its advice back.
        let gone: Vec<String> = running
            .iter()
            .filter(|(id, r)| wanted.get(*id) != Some(&r.binding))
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            let Some(old) = running.remove(&id) else {
                continue;
            };
            old.cancel.cancel();
            if !wanted.contains_key(&id) {
                if let Some(rt) = state.runtime().get(&StreamId::new(&id)) {
                    withdraw(&rt.backup, &old.binding.source());
                }
                states.remove(&id);
            }
        }
        for (id, binding) in wanted {
            if running.contains_key(&id) {
                continue;
            }
            states.begin(&id, &binding.hook);
            let task_cancel = cancel.child_token();
            let driver = Driver {
                state: state.clone(),
                states: Arc::clone(&states),
                stream: id.clone(),
                binding: binding.clone(),
                unit,
            };
            tokio::spawn(driver.run(task_cancel.clone()));
            running.insert(
                id,
                Running {
                    binding,
                    cancel: task_cancel,
                },
            );
        }
    }
    for r in running.values() {
        r.cancel.cancel();
    }
}

/// Drops the preference of `source` from `handle` (one that someone else set stays).
fn withdraw(handle: &BackupHandle, source: &str) {
    if handle.preference().is_some_and(|p| p.source == source) {
        handle.set_preference(None);
    }
}

/// The task of one stream.
struct Driver {
    state: ApiState,
    states: Arc<SelectStates>,
    stream: String,
    binding: Binding,
    unit: Duration,
}

/// How a try to ask ended.
enum Skip {
    /// The stream does not run (yet), nothing was asked.
    NotRunning,
    /// The question went out (whatever came back).
    Asked,
}

impl Driver {
    async fn run(self, cancel: CancellationToken) {
        let id = StreamId::new(&self.stream);
        let mut events = self.state.runtime().events().subscribe();
        let refresh = (self.binding.refresh_s > 0).then(|| self.unit * self.binding.refresh_s);
        // Ask at start; the event triggers coalesce into `debounce`.
        let mut pending: Option<Reason> = Some(Reason::Start);
        let mut due: Option<Instant> = Some(Instant::now());
        let mut refresh_at: Option<Instant> = refresh.map(|r| Instant::now() + r);
        // The runtime the last question was asked about: another one means the stream was
        // rebuilt (a start of its own).
        let mut seen: Option<Arc<StreamRuntime>> = None;
        loop {
            let deadline = [due, refresh_at].into_iter().flatten().min();
            tokio::select! {
                () = cancel.cancelled() => break,
                event = events.recv() => match event {
                    Ok(event) => {
                        if let Some(reason) = trigger(&event, &id) {
                            pending = pending.max(Some(reason));
                            due.get_or_insert_with(|| Instant::now() + DEBOUNCE);
                        }
                    }
                    // Events were missed: the health of an input may have changed.
                    Err(RecvError::Lagged(_)) => {
                        pending = pending.max(Some(Reason::Health));
                        due.get_or_insert_with(|| Instant::now() + DEBOUNCE);
                    }
                    Err(RecvError::Closed) => break,
                },
                () = sleep_until(deadline) => {
                    let now = Instant::now();
                    let mut reason = pending.take();
                    if due.is_some_and(|d| now >= d) {
                        due = None;
                    }
                    if refresh_at.is_some_and(|r| now >= r) {
                        reason = reason.max(Some(Reason::Interval));
                    }
                    let Some(mut reason) = reason else { continue };
                    let runtime = self.state.runtime().get(&id);
                    if let Some(rt) = &runtime
                        && seen.as_ref().is_none_or(|s| !Arc::ptr_eq(s, rt))
                    {
                        if seen.is_some() {
                            reason = Reason::Start;
                        }
                        seen = Some(Arc::clone(rt));
                    }
                    if matches!(self.ask(runtime, reason).await, Skip::NotRunning) {
                        // The stream does not run (yet): try again soon.
                        pending = pending.max(Some(reason));
                        due = Some(Instant::now() + DEBOUNCE);
                    }
                    refresh_at = refresh.map(|r| Instant::now() + r);
                }
            }
        }
    }

    /// Asks the hook and hands the advice to the controller.
    async fn ask(&self, runtime: Option<Arc<StreamRuntime>>, reason: Reason) -> Skip {
        let Some(runtime) = runtime else {
            return Skip::NotRunning;
        };
        let status = runtime.backup.status();
        if status.inputs.is_empty() {
            return Skip::NotRunning;
        }
        let source = self.binding.source();
        let config = self.state.config().config();
        let caller = self
            .state
            .hooks()
            .get(&config, &self.binding.hook)
            .filter(|c| matches!(c.def(), HookEndpoint::InputSelect(_)) && c.def().enabled());
        let Some(caller) = caller else {
            self.fail(reason, "the hook does not exist or is disabled".to_owned());
            return Skip::Asked;
        };
        let fields = request(&self.stream, &self.binding, reason, &status);
        let opts = CallOpts {
            slot_wait: SlotWait::WithinTimeout,
            answer_cap: DEFAULT_ANSWER_CAP,
            test: false,
            notify: false,
        };
        let result = caller.call(&fields, opts).await;
        // The stream may have been rebuilt while the call ran; the handle of the stream that
        // runs now gets the advice.
        let handle = self
            .state
            .runtime()
            .get(&StreamId::new(&self.stream))
            .map_or(runtime.backup.clone(), |rt| rt.backup.clone());
        match result {
            Ok(HookAnswer::NoOpinion) => {
                withdraw(&handle, &source);
                self.settle(reason, SelectOutcome::NoOpinion, None, &Advice::none());
            }
            Ok(HookAnswer::Answer(bytes)) => {
                let known: Vec<&str> = status.inputs.iter().map(|i| i.id.as_str()).collect();
                match parse(&bytes, &known) {
                    Ok(advice) if advice.is_empty() => {
                        withdraw(&handle, &source);
                        self.settle(reason, SelectOutcome::NoOpinion, None, &advice);
                    }
                    Ok(advice) => {
                        let ttl = self.ttl(&advice);
                        let preference = Preference {
                            source: source.clone(),
                            prefer: advice.prefer.clone(),
                            avoid: advice.avoid.iter().cloned().collect(),
                            until: Instant::now() + ttl,
                        };
                        handle.set_preference(Some(preference));
                        self.settle(reason, SelectOutcome::Advice, Some(ttl), &advice);
                    }
                    Err(why) => self.fail(reason, why),
                }
            }
            Ok(HookAnswer::Refused {
                status,
                reason: why,
            }) => {
                let why = why.map_or_else(String::new, |w| format!(": {w}"));
                self.fail(reason, format!("the hook refused (HTTP {status}){why}"));
            }
            Err(failure) => self.fail(reason, failure.to_string()),
        }
        Skip::Asked
    }

    /// The TTL of `advice`: the hook's `ttl_s`, else three times `refresh_s` (a day when the
    /// task asks on events only), at most a day.
    fn ttl(&self, advice: &Advice) -> Duration {
        let seconds = advice
            .ttl_s
            .filter(|t| *t > 0)
            .unwrap_or_else(|| match self.binding.refresh_s {
                0 => MAX_TTL_S,
                r => u64::from(r) * 3,
            })
            .min(MAX_TTL_S);
        self.unit * u32::try_from(seconds).unwrap_or(u32::MAX)
    }

    /// Records a question that gave an answer.
    fn settle(
        &self,
        reason: Reason,
        outcome: SelectOutcome,
        ttl: Option<Duration>,
        advice: &Advice,
    ) {
        let until = ttl.map(|t| super::now_ms() + u64::try_from(t.as_millis()).unwrap_or(0));
        self.states.update(&self.stream, |s| {
            s.last_asked_ms = Some(super::now_ms());
            s.last_reason = Some(reason.as_str());
            s.outcome = Some(outcome);
            s.error = None;
            s.asked += 1;
            if outcome == SelectOutcome::Advice {
                s.prefer.clone_from(&advice.prefer);
                s.avoid.clone_from(&advice.avoid);
                s.until_ms = until;
            } else {
                s.prefer = None;
                s.avoid.clear();
                s.until_ms = None;
            }
        });
    }

    /// Records a question that gave no usable answer. The advice in force stays until it
    /// lapses.
    fn fail(&self, reason: Reason, why: String) {
        let first = self
            .states
            .get(&self.stream)
            .is_none_or(|s| s.outcome != Some(SelectOutcome::Failed));
        if first {
            tracing::warn!(target: "gammity_api::hooks", hook = %self.binding.hook, stream = %self.stream, "input.select failed: {why}");
        } else {
            tracing::debug!(target: "gammity_api::hooks", hook = %self.binding.hook, stream = %self.stream, "input.select failed: {why}");
        }
        self.states.update(&self.stream, |s| {
            s.last_asked_ms = Some(super::now_ms());
            s.last_reason = Some(reason.as_str());
            s.outcome = Some(SelectOutcome::Failed);
            s.error = Some(why);
            s.asked += 1;
            s.failed += 1;
            // What is in force is whatever the controller still holds; the state shows the
            // last advice until it lapses.
            if s.until_ms.is_some_and(|u| u <= super::now_ms()) {
                s.prefer = None;
                s.avoid.clear();
                s.until_ms = None;
            }
        });
    }
}

/// Waits until `deadline` (for ever without one).
async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// What a stream event means for the question, when it concerns this stream.
fn trigger(event: &StreamEvent, id: &StreamId) -> Option<Reason> {
    if event.stream != *id {
        return None;
    }
    match event.kind {
        StreamEventKind::InputSwitch | StreamEventKind::Manual => Some(Reason::Switch),
        StreamEventKind::InputDown | StreamEventKind::InputUp | StreamEventKind::AllFailed => {
            Some(Reason::Health)
        }
        _ => None,
    }
}

/// The request fields of `input.select` (the common fields are added by the caller).
fn request(stream: &str, binding: &Binding, reason: Reason, status: &BackupStatus) -> Value {
    request_fields(stream, &binding.params, reason.as_str(), status)
}

/// The request fields of `input.select` for any caller, the status route's test included: the
/// stream, the binding's `params`, why the hook is asked, and every input with its state.
#[must_use]
pub(crate) fn request_fields(
    stream: &str,
    params: &BTreeMap<String, String>,
    reason: &str,
    status: &BackupStatus,
) -> Value {
    let inputs: Vec<Value> = status
        .inputs
        .iter()
        .map(|i| {
            let conditions: Vec<&str> = match i.health {
                Health::Unhealthy(cause) => vec![cause.as_str()],
                _ => Vec::new(),
            };
            json!({
                "id": i.id,
                "priority": i.priority,
                "state": i.health.as_str(),
                "active": status.active.as_deref() == Some(i.id.as_str()),
                "conditions": conditions,
            })
        })
        .collect();
    json!({
        "stream": stream,
        "params": params,
        "reason": reason,
        "active": status.active,
        "manual": status.manual,
        "inputs": inputs,
    })
}

/// A parsed answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Advice {
    /// The input to put on air while it is healthy.
    pub(crate) prefer: Option<String>,
    /// The inputs to use only as a last resort.
    pub(crate) avoid: Vec<String>,
    /// How long the advice holds, in seconds, when the hook said.
    pub(crate) ttl_s: Option<u64>,
}

impl Advice {
    fn none() -> Self {
        Self {
            prefer: None,
            avoid: Vec::new(),
            ttl_s: None,
        }
    }

    /// No opinion: nothing preferred, nothing avoided.
    pub(crate) fn is_empty(&self) -> bool {
        self.prefer.is_none() && self.avoid.is_empty()
    }
}

/// Reads an answer; every input it names must be one of `known`.
pub(crate) fn parse(bytes: &[u8], known: &[&str]) -> Result<Advice, String> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| "the answer is not valid JSON".to_owned())?;
    let Value::Object(map) = value else {
        return Err("the answer is not a JSON object".to_owned());
    };
    let input = |name: &str, v: &Value| -> Result<String, String> {
        let id = v
            .as_str()
            .ok_or_else(|| format!("`{name}` must name inputs as text"))?;
        if known.contains(&id) {
            Ok(id.to_owned())
        } else {
            Err(format!("`{name}` names an unknown input: {}", clean(id)))
        }
    };
    let prefer = match map.get("prefer") {
        None | Some(Value::Null) => None,
        Some(v) => Some(input("prefer", v)?),
    };
    let mut avoid: Vec<String> = Vec::new();
    match map.get("avoid") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for item in items {
                let id = input("avoid", item)?;
                if !avoid.contains(&id) {
                    avoid.push(id);
                }
            }
        }
        Some(_) => return Err("`avoid` must be a list of input ids".to_owned()),
    }
    let ttl_s = match map.get("ttl_s") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| "`ttl_s` must be a whole number of seconds".to_owned())?,
        ),
    };
    Ok(Advice {
        prefer,
        avoid,
        ttl_s,
    })
}

/// Hook-supplied text for a message: no control characters, cut to [`MAX_TEXT`] characters.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KNOWN: [&str; 3] = ["main", "backup", "sat"];

    fn parsed(text: &str) -> Result<Advice, String> {
        parse(text.as_bytes(), &KNOWN)
    }

    #[test]
    fn an_answer_names_known_inputs() {
        let a = parsed(r#"{"prefer":"backup","avoid":["main","main","sat"],"ttl_s":300}"#).unwrap();
        assert_eq!(a.prefer.as_deref(), Some("backup"));
        assert_eq!(a.avoid, ["main", "sat"]);
        assert_eq!(a.ttl_s, Some(300));
        assert!(!a.is_empty());
    }

    #[test]
    fn an_answer_without_inputs_is_no_opinion() {
        assert!(parsed("{}").unwrap().is_empty());
        assert!(
            parsed(r#"{"ttl_s":5,"prefer":null,"avoid":[]}"#)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn an_unknown_input_is_a_failure() {
        let why = parsed(r#"{"prefer":"nope"}"#).unwrap_err();
        assert!(why.contains("prefer") && why.contains("nope"), "{why}");
        let why = parsed(r#"{"avoid":["main","nope"]}"#).unwrap_err();
        assert!(why.contains("avoid"), "{why}");
    }

    #[test]
    fn nonsense_is_a_failure() {
        for text in [
            "[]",
            "3",
            "not json",
            r#"{"prefer":3}"#,
            r#"{"avoid":"main"}"#,
            r#"{"avoid":[1]}"#,
            r#"{"prefer":"main","ttl_s":-1}"#,
            r#"{"prefer":"main","ttl_s":"soon"}"#,
            r#"{"prefer":"main","ttl_s":1.5}"#,
        ] {
            assert!(parsed(text).is_err(), "{text}");
        }
    }

    #[test]
    fn hook_text_in_a_message_is_cleaned() {
        let long = format!("x\u{1b}[31m{}", "y".repeat(500));
        let why = parsed(&format!(
            r#"{{"prefer":"{}"}}"#,
            long.replace('\u{1b}', "\\u001b")
        ))
        .unwrap_err();
        assert!(!why.contains('\u{1b}'));
        assert!(why.chars().count() < 120, "{why}");
    }

    #[test]
    fn events_of_other_streams_do_not_trigger() {
        let event = |stream: &str, kind| StreamEvent {
            stream: StreamId::new(stream),
            kind,
            input: None,
            from: None,
            reason: String::new(),
            at_ms: 0,
            switch: None,
        };
        let id = StreamId::new("a");
        assert_eq!(
            trigger(&event("a", StreamEventKind::InputSwitch), &id),
            Some(Reason::Switch)
        );
        assert_eq!(
            trigger(&event("a", StreamEventKind::InputDown), &id),
            Some(Reason::Health)
        );
        assert_eq!(
            trigger(&event("b", StreamEventKind::InputSwitch), &id),
            None
        );
        assert_eq!(trigger(&event("a", StreamEventKind::BlackStart), &id), None);
    }

    #[test]
    fn the_state_survives_a_restart_of_the_task_with_the_same_hook() {
        let states = SelectStates::default();
        states.begin("a", "noc");
        states.update("a", |s| s.asked = 4);
        states.begin("a", "noc");
        assert_eq!(states.get("a").unwrap().asked, 4);
        states.begin("a", "other");
        assert_eq!(states.get("a").unwrap().asked, 0);
        states.remove("a");
        assert!(states.snapshot().is_empty());
    }

    #[test]
    fn the_request_lists_the_inputs_with_their_state() {
        use gammity_core::InputBackupStatus;
        use gammity_core::stream::backup::Cause;
        let status = BackupStatus {
            active: Some("main".into()),
            manual: Some("backup".into()),
            inputs: vec![
                InputBackupStatus {
                    id: "main".into(),
                    priority: 1,
                    running: true,
                    health: Health::Healthy,
                    since_ms: None,
                    avoided: false,
                },
                InputBackupStatus {
                    id: "backup".into(),
                    priority: 2,
                    running: true,
                    health: Health::Unhealthy(Cause::NoData),
                    since_ms: None,
                    avoided: false,
                },
            ],
            ..BackupStatus::default()
        };
        let binding = Binding {
            hook: "noc".into(),
            params: BTreeMap::from([("site".to_owned(), "a".to_owned())]),
            refresh_s: 60,
        };
        let v = request("s", &binding, Reason::Health, &status);
        assert_eq!(v["stream"], "s");
        assert_eq!(v["reason"], "health");
        assert_eq!(v["active"], "main");
        assert_eq!(v["manual"], "backup");
        assert_eq!(v["params"]["site"], "a");
        assert_eq!(v["inputs"][0]["state"], "healthy");
        assert_eq!(v["inputs"][0]["active"], true);
        assert_eq!(v["inputs"][1]["state"], "unhealthy");
        assert_eq!(v["inputs"][1]["conditions"][0], "no_data");
    }
}
