//! One hook call, whatever the transport: the slot (`max_concurrency`) with the slot-wait
//! rule of AD-H7, the breaker (AD-H8), the answer cap, the outcome, the counters and the
//! "log once when it starts failing, once when it works again" pattern.
//!
//! Log target `gammity_api::hooks`. A call logs at `debug` with the hook id, the hook point,
//! the duration and the result only; never a URL, a body or a header value.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gammity_config::model::{HookEndpoint, WebhookEvent};
use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;

use super::breaker::{Admit, Breaker};
use super::exec::{KILL_GRACE, SCRIPTS_OFF, ScriptTransport, Scripts};
use super::http::HttpTransport;
use super::stats::{CallResult, HookStats, InFlight};
use super::{AlertSlot, sign};
use crate::monitoring::AlertEvent;

/// The answer cap of every hook point but `epg.fetch`.
pub const DEFAULT_ANSWER_CAP: usize = 64 * 1024;
/// The answer cap of `epg.fetch`.
pub const EPG_ANSWER_CAP: usize = 32 * 1024 * 1024;
/// The answer cap of `source.discover`.
pub const DISCOVER_ANSWER_CAP: usize = 8 * 1024 * 1024;
/// How long an `input.resolve` call waits for a free slot (on top of `timeout_ms`).
pub const RESOLVE_SLOT_WAIT: Duration = Duration::from_secs(30);
/// Longest reason or error text taken over from a hook.
const MAX_TEXT: usize = 200;

/// What a hook said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookAnswer {
    /// A JSON object (as received; at most the answer cap). Up to [`DEFAULT_ANSWER_CAP`] it
    /// was checked to be a non-empty JSON object; above that the caller parses it.
    Answer(Vec<u8>),
    /// `204`, an empty body or `{}`: do what gammity would do without the hook.
    NoOpinion,
    /// An explicit refusal (`4xx`): the hook worked and said no.
    Refused {
        /// The HTTP status (a script's refusal is reported as `403`).
        status: u16,
        /// The hook's `reason`, cleaned of control characters and cut to 200 characters.
        reason: Option<String>,
    },
}

/// Why a hook gave no usable answer. The hook's failure policy decides what happens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookFailure {
    /// No answer within `timeout_ms`, or no free slot in time.
    Timeout,
    /// The request failed (without the URL).
    Transport(String),
    /// A status that is neither 200, 204 nor 4xx.
    Status(u16),
    /// A body that is not a JSON object.
    BadBody(String),
    /// A body larger than the answer cap.
    TooLarge,
    /// Not sent: the breaker is open.
    BreakerOpen,
    /// The definition cannot be used (an unresolvable secret, scripts off).
    Broken(String),
}

impl HookFailure {
    /// Whether the failure counts towards opening the breaker (the hook itself misbehaved).
    fn counts(&self) -> bool {
        matches!(
            self,
            Self::Timeout
                | Self::Transport(_)
                | Self::Status(_)
                | Self::BadBody(_)
                | Self::TooLarge
        )
    }

    fn result(&self) -> CallResult {
        match self {
            Self::Timeout => CallResult::Timeout,
            Self::BreakerOpen => CallResult::BreakerOpen,
            _ => CallResult::Error,
        }
    }
}

impl std::fmt::Display for HookFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout => f.write_str("no answer in time"),
            Self::Transport(e) => write!(f, "request failed: {e}"),
            Self::Status(s) => write!(f, "unexpected HTTP status {s}"),
            Self::BadBody(why) => write!(f, "unusable answer: {why}"),
            Self::TooLarge => f.write_str("the answer is larger than allowed"),
            Self::BreakerOpen => {
                f.write_str("not asked: the hook failed repeatedly, waiting before the next try")
            }
            Self::Broken(why) => write!(f, "the hook cannot be used: {why}"),
        }
    }
}

/// How long a call may wait for a free slot (AD-H7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotWait {
    /// At most this long, on top of `timeout_ms` (`input.resolve`: many inputs starting at
    /// once queue instead of timing out).
    Separate(Duration),
    /// Inside `timeout_ms` (`config.validate`).
    WithinTimeout,
}

/// The per-call options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallOpts {
    pub slot_wait: SlotWait,
    /// The largest answer accepted.
    pub answer_cap: usize,
    /// A test call (`POST /hooks/test`): `test: true` in the body, the breaker is neither
    /// asked nor told, nothing is counted.
    pub test: bool,
    /// A notify call (a batch of events): any `2xx` (a script: exit status `0`) acknowledges
    /// the batch and is [`HookAnswer::NoOpinion`] whatever the body; `408` and `429` are
    /// [`HookFailure::Status`] (retried, and counted by the breaker); any other `4xx` (a
    /// script: exit status `10`) is [`HookAnswer::Refused`] (the batch is dropped).
    pub notify: bool,
}

impl CallOpts {
    /// `input.resolve`: a separate slot wait of 30 s, the default cap.
    #[must_use]
    pub fn resolve() -> Self {
        Self {
            slot_wait: SlotWait::Separate(RESOLVE_SLOT_WAIT),
            answer_cap: DEFAULT_ANSWER_CAP,
            test: false,
            notify: false,
        }
    }

    /// `config.validate`: the slot wait counts inside `timeout_ms`, the default cap.
    #[must_use]
    pub fn validate() -> Self {
        Self {
            slot_wait: SlotWait::WithinTimeout,
            answer_cap: DEFAULT_ANSWER_CAP,
            test: false,
            notify: false,
        }
    }

    /// `epg.fetch`: a separate slot wait of 30 s and a cap of 32 MiB.
    #[must_use]
    pub fn epg() -> Self {
        Self {
            slot_wait: SlotWait::Separate(RESOLVE_SLOT_WAIT),
            answer_cap: EPG_ANSWER_CAP,
            test: false,
            notify: false,
        }
    }

    /// `output.resolve`: like `input.resolve` (a separate slot wait of 30 s, the default cap).
    #[must_use]
    pub fn output_resolve() -> Self {
        Self::resolve()
    }

    /// A notify delivery (`session.events` and the other event hooks): the slot wait counts
    /// inside `timeout_ms` (delivery is one batch at a time anyway), the default cap (the body
    /// is not read), and the acknowledgement rule of [`CallOpts::notify`].
    #[must_use]
    pub fn notify() -> Self {
        Self {
            slot_wait: SlotWait::WithinTimeout,
            answer_cap: DEFAULT_ANSWER_CAP,
            test: false,
            notify: true,
        }
    }

    /// `source.discover`: the slot wait counts inside `timeout_ms`, a cap of 8 MiB (an answer
    /// above the default cap is handed over unparsed, for the caller to parse off the async
    /// threads).
    #[must_use]
    pub fn discover() -> Self {
        Self {
            slot_wait: SlotWait::WithinTimeout,
            answer_cap: DISCOVER_ANSWER_CAP,
            test: false,
            notify: false,
        }
    }

    /// The same options for a test call.
    #[must_use]
    pub fn as_test(mut self) -> Self {
        self.test = true;
        self
    }
}

/// How a transport reads and sorts an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Reading {
    /// The largest answer accepted.
    pub cap: usize,
    /// Up to this size an answer is checked to be a JSON object by the transport.
    pub default_cap: usize,
    /// The acknowledgement rule of a notify call ([`CallOpts::notify`]).
    pub notify: bool,
}

impl Reading {
    fn of(opts: CallOpts) -> Self {
        Self {
            cap: opts.answer_cap,
            default_cap: DEFAULT_ANSWER_CAP,
            notify: opts.notify,
        }
    }
}

/// How the hook is reached.
pub(crate) enum Transport {
    Http(Box<HttpTransport>),
    /// A local script (`exec`), only while the switch is on.
    Script(Box<ScriptTransport>),
}

/// The state of a hook for the status page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HookState {
    /// Not called yet.
    Idle,
    /// The last call worked.
    Ok,
    /// The last call failed; the breaker is still closed.
    Failing,
    /// The breaker is open.
    Open,
    /// The definition cannot be used.
    Broken,
}

/// Makes the calls of one hook endpoint. Built by [`super::HookSet`]; kept across config
/// changes that leave its definition alone (with its pool, breaker and counters).
pub struct HookCaller {
    def: HookEndpoint,
    /// `Err`: why the definition cannot be used.
    transport: Result<Transport, String>,
    timeout: Duration,
    slots: Semaphore,
    breaker: Mutex<Breaker>,
    episode: Mutex<Episode>,
    stats: HookStats,
    alerts: AlertSlot,
    host: Option<String>,
}

/// The logging and alerting state of a failure episode.
#[derive(Debug, Default)]
struct Episode {
    /// The start of the failure was logged.
    failing: bool,
    /// `hook_failing` was published (the breaker opened); `hook_recovered` follows.
    alerted: bool,
}

impl std::fmt::Debug for HookCaller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookCaller")
            .field("id", &self.def.id())
            .field("type", &self.def.kind())
            .finish_non_exhaustive()
    }
}

impl HookCaller {
    /// Builds the caller of `def`; a definition that cannot be used is logged once and makes
    /// every call [`HookFailure::Broken`].
    /// `scripts` is the script switch of the process (`None`: off).
    pub(crate) fn build(
        def: &HookEndpoint,
        alerts: AlertSlot,
        scripts: Option<&Arc<Scripts>>,
    ) -> Self {
        Self::build_with(def, alerts, Breaker::default(), scripts)
    }

    pub(crate) fn build_with(
        def: &HookEndpoint,
        alerts: AlertSlot,
        breaker: Breaker,
        scripts: Option<&Arc<Scripts>>,
    ) -> Self {
        let transport = match (def.url(), def.exec(), scripts) {
            (Some(url), None, _) => {
                HttpTransport::new(def, url).map(|t| Transport::Http(Box::new(t)))
            }
            (None, Some(exec), Some(scripts)) => {
                ScriptTransport::new(def, exec, Arc::clone(scripts))
                    .map(|t| Transport::Script(Box::new(t)))
            }
            (None, Some(_), None) => Err(SCRIPTS_OFF.to_owned()),
            _ => Err("exactly one of `url` and `exec` must be set".to_owned()),
        };
        if let Err(why) = &transport {
            tracing::warn!(target: "gammity_api::hooks", hook = def.id(), point = def.hook_point(), "hook unusable: {why}");
        }
        let slots = usize::try_from(def.max_concurrency().clamp(1, 1024)).unwrap_or(1);
        Self {
            def: def.clone(),
            transport,
            timeout: Duration::from_millis(u64::from(def.timeout_ms().max(1))),
            slots: Semaphore::new(slots),
            breaker: Mutex::new(breaker),
            episode: Mutex::new(Episode::default()),
            stats: HookStats::default(),
            alerts,
            host: crate::sys::hostname(),
        }
    }

    /// The hook id.
    #[must_use]
    pub fn id(&self) -> &str {
        self.def.id()
    }

    /// The definition this caller was built from.
    #[must_use]
    pub fn def(&self) -> &HookEndpoint {
        &self.def
    }

    /// The counters.
    #[must_use]
    pub fn stats(&self) -> &HookStats {
        &self.stats
    }

    /// `http` or `script`.
    #[must_use]
    pub fn transport_name(&self) -> &'static str {
        if self.def.is_script() {
            "script"
        } else {
            "http"
        }
    }

    /// Why the hook cannot be used, if it cannot.
    #[must_use]
    pub fn broken(&self) -> Option<String> {
        match &self.transport {
            Err(why) => Some(why.clone()),
            Ok(_) => None,
        }
    }

    /// The state for the status page.
    #[must_use]
    pub fn state(&self) -> HookState {
        if self.broken().is_some() {
            return HookState::Broken;
        }
        let breaker = self.breaker.lock().unwrap_or_else(PoisonError::into_inner);
        if breaker.is_open(Instant::now()) {
            HookState::Open
        } else if breaker.consecutive_failures() > 0 {
            HookState::Failing
        } else if self.stats.calls() == 0 {
            HookState::Idle
        } else {
            HookState::Ok
        }
    }

    /// Calls the hook with the fields of its hook point (a JSON object; the common fields
    /// `hook`, `v`, `id`, `time`, `host`, `gammity_version` and `test` are added here).
    /// One attempt: the caller's own loop is the retry (AD-H6).
    ///
    /// # Errors
    ///
    /// [`HookFailure`] when the hook gave no usable answer.
    pub async fn call(&self, fields: &Value, opts: CallOpts) -> Result<HookAnswer, HookFailure> {
        let started = Instant::now();
        let mut sent = false;
        let result = self.attempt(fields, opts, &mut sent).await;
        let duration = started.elapsed();
        let duration_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        let label = match &result {
            Ok(HookAnswer::Refused { .. }) => CallResult::Refused,
            Ok(_) => CallResult::Ok,
            Err(f) => f.result(),
        };
        tracing::debug!(
            target: "gammity_api::hooks",
            hook = self.def.id(),
            point = self.def.hook_point(),
            duration_ms,
            result = label.as_str(),
            test = opts.test,
            "hook call"
        );
        if !opts.test {
            let error = result.as_ref().err().map(|f| clean_text(&f.to_string()));
            self.stats.record(label, duration_ms, error);
            if sent {
                self.after(&result);
            }
        }
        result
    }

    /// One attempt. `sent` tells whether the request went out (only then the breaker hears
    /// how it went).
    async fn attempt(
        &self,
        fields: &Value,
        opts: CallOpts,
        sent: &mut bool,
    ) -> Result<HookAnswer, HookFailure> {
        let transport = match &self.transport {
            Err(why) => return Err(HookFailure::Broken(why.clone())),
            Ok(t) => t,
        };
        let trial = if opts.test {
            None
        } else {
            let mut breaker = self.breaker.lock().unwrap_or_else(PoisonError::into_inner);
            match breaker.admit(Instant::now()) {
                Admit::Go => None,
                Admit::Trial => Some(TrialGuard {
                    breaker: &self.breaker,
                    done: false,
                }),
                Admit::Reject => return Err(HookFailure::BreakerOpen),
            }
        };
        let delivery = sign::delivery_id();
        let body = self.body(fields, &delivery, opts.test);
        let point = self.def.hook_point();
        let went_out = AtomicBool::new(false);
        let (stats, went_out_ref, delivery_ref) = (&self.stats, &went_out, delivery.as_str());
        // A script stops itself at the deadline (killing its process group and reaping it);
        // the outer limit only catches what that could not end.
        let grace = match transport {
            Transport::Http(_) => Duration::ZERO,
            Transport::Script(_) => KILL_GRACE,
        };
        let request = move |deadline: tokio::time::Instant| async move {
            let _in_flight = InFlight::new(stats);
            went_out_ref.store(true, Ordering::Relaxed);
            match transport {
                Transport::Http(t) => t.send(point, delivery_ref, body, Reading::of(opts)).await,
                Transport::Script(t) => {
                    t.send(point, delivery_ref, body, Reading::of(opts), deadline)
                        .await
                }
            }
        };
        let result = match opts.slot_wait {
            SlotWait::Separate(wait) => {
                match tokio::time::timeout(wait, self.slots.acquire()).await {
                    Ok(Ok(_permit)) => {
                        let deadline = tokio::time::Instant::now() + self.timeout;
                        tokio::time::timeout_at(deadline + grace, request(deadline))
                            .await
                            .unwrap_or(Err(HookFailure::Timeout))
                    }
                    _ => Err(HookFailure::Timeout),
                }
            }
            SlotWait::WithinTimeout => {
                let deadline = tokio::time::Instant::now() + self.timeout;
                tokio::time::timeout_at(deadline + grace, async {
                    let _permit = tokio::time::timeout_at(deadline, self.slots.acquire())
                        .await
                        .map_err(|_| HookFailure::Timeout)?
                        .map_err(|_| HookFailure::Timeout)?;
                    request(deadline).await
                })
                .await
                .unwrap_or(Err(HookFailure::Timeout))
            }
        };
        *sent = went_out.load(Ordering::Relaxed);
        if let Some(mut guard) = trial {
            // A trial that never went out (no slot), or ended in a failure that is not the
            // hook's (a script refused by the directory checks), tells nothing: let the next
            // call try.
            guard.done = *sent && !matches!(&result, Err(f) if !f.counts());
        }
        result
    }

    /// The request body: the fields of the hook point plus the common fields.
    fn body(&self, fields: &Value, delivery: &str, test: bool) -> Vec<u8> {
        let mut map = match fields {
            Value::Object(m) => m.clone(),
            _ => Map::new(),
        };
        map.insert("hook".into(), json!(self.def.hook_point()));
        map.insert("v".into(), json!(sign::PAYLOAD_VERSION));
        map.insert("id".into(), json!(delivery));
        map.insert(
            "time".into(),
            json!(crate::monitoring::rfc3339_utc(std::time::SystemTime::now())),
        );
        if let Some(host) = &self.host {
            map.insert("host".into(), json!(host));
        }
        map.insert("gammity_version".into(), json!(env!("CARGO_PKG_VERSION")));
        if test {
            map.insert("test".into(), json!(true));
        }
        serde_json::to_vec(&Value::Object(map)).unwrap_or_default()
    }

    /// Tells the breaker, the failure log and the alert bus how a call that went out ended.
    fn after(&self, result: &Result<HookAnswer, HookFailure>) {
        let now = Instant::now();
        match result {
            Err(failure) if failure.counts() => {
                let opened = self
                    .breaker
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .failure(now);
                let mut episode = self.episode.lock().unwrap_or_else(PoisonError::into_inner);
                if episode.failing {
                    tracing::debug!(target: "gammity_api::hooks", hook = self.def.id(), point = self.def.hook_point(), "hook failed: {failure}");
                } else {
                    tracing::warn!(target: "gammity_api::hooks", hook = self.def.id(), point = self.def.hook_point(), "hook failed: {failure}");
                    episode.failing = true;
                }
                if opened && !episode.alerted {
                    episode.alerted = true;
                    drop(episode);
                    self.publish(
                        WebhookEvent::HookFailing,
                        Some(clean_text(&failure.to_string())),
                    );
                }
            }
            // Broken and breaker-open calls never went out.
            Err(_) => {}
            Ok(_) => {
                self.breaker
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .success();
                let mut episode = self.episode.lock().unwrap_or_else(PoisonError::into_inner);
                if episode.failing {
                    tracing::info!(target: "gammity_api::hooks", hook = self.def.id(), point = self.def.hook_point(), "hook works again");
                }
                let alerted = episode.alerted;
                *episode = Episode::default();
                drop(episode);
                if alerted {
                    self.publish(WebhookEvent::HookRecovered, None);
                }
            }
        }
    }

    fn publish(&self, kind: WebhookEvent, reason: Option<String>) {
        let mut event = AlertEvent::new(kind, "");
        event.input = Some(self.def.id().to_owned());
        event.reason = reason;
        self.alerts.publish(event);
    }

    #[cfg(test)]
    pub(crate) fn breaker_state(&self) -> Breaker {
        self.breaker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Releases the breaker's trial when the trial call ends without telling the breaker (it was
/// cancelled, or never got a slot).
struct TrialGuard<'a> {
    breaker: &'a Mutex<Breaker>,
    /// The outcome reached the breaker (or will, through `after`).
    done: bool,
}

impl Drop for TrialGuard<'_> {
    fn drop(&mut self) {
        if !self.done {
            self.breaker
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .abandon_trial(Instant::now());
        }
    }
}

/// Sorts an answer body of a `200` (or a script's exit status `0`) out: nothing, `{}` or only
/// white space is "no opinion"; up to `default_cap` bytes it must be a JSON object; above
/// that (a raised cap) it must at least start like one and is parsed by the caller.
///
/// # Errors
///
/// [`HookFailure::BadBody`] for anything that is not a JSON object.
pub(crate) fn classify_answer(
    bytes: Vec<u8>,
    default_cap: usize,
) -> Result<HookAnswer, HookFailure> {
    let Some(first) = bytes.iter().position(|b| !b.is_ascii_whitespace()) else {
        return Ok(HookAnswer::NoOpinion);
    };
    if bytes[first] != b'{' {
        return Err(HookFailure::BadBody(
            "the answer is not a JSON object".to_owned(),
        ));
    }
    if bytes.len() > default_cap {
        return Ok(HookAnswer::Answer(bytes));
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(m)) if m.is_empty() => Ok(HookAnswer::NoOpinion),
        Ok(Value::Object(_)) => Ok(HookAnswer::Answer(bytes)),
        Ok(_) | Err(_) => Err(HookFailure::BadBody(
            "the answer is not valid JSON".to_owned(),
        )),
    }
}

/// The `reason` of a refusal body, if it has a readable one.
pub(crate) fn refusal_reason(bytes: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    let reason = value.get("reason")?.as_str()?;
    let cleaned = clean_text(reason);
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Text from a hook, safe to log and show: no control characters, at most 200 characters.
#[must_use]
pub(crate) fn clean_text(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT)
        .collect::<String>()
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bodies_are_sorted_out() {
        let cap = DEFAULT_ANSWER_CAP;
        assert_eq!(classify_answer(Vec::new(), cap), Ok(HookAnswer::NoOpinion));
        assert_eq!(
            classify_answer(b" \n".to_vec(), cap),
            Ok(HookAnswer::NoOpinion)
        );
        assert_eq!(
            classify_answer(b" {} ".to_vec(), cap),
            Ok(HookAnswer::NoOpinion)
        );
        assert_eq!(
            classify_answer(br#"{"url":"x"}"#.to_vec(), cap),
            Ok(HookAnswer::Answer(br#"{"url":"x"}"#.to_vec()))
        );
        assert!(matches!(
            classify_answer(b"[1]".to_vec(), cap),
            Err(HookFailure::BadBody(_))
        ));
        assert!(matches!(
            classify_answer(b"{\"a\":".to_vec(), cap),
            Err(HookFailure::BadBody(_))
        ));
        assert!(matches!(
            classify_answer(b"ok".to_vec(), cap),
            Err(HookFailure::BadBody(_))
        ));
        // Above the default cap the caller parses; it must still look like an object.
        let big = format!("{{\"a\":\"{}\"}}", "x".repeat(10));
        assert_eq!(
            classify_answer(big.clone().into_bytes(), 4),
            Ok(HookAnswer::Answer(big.into_bytes()))
        );
    }

    #[test]
    fn reasons_are_cleaned_and_cut() {
        assert_eq!(
            refusal_reason(br#"{"reason":"no\u0007 token\n"}"#).as_deref(),
            Some("no token")
        );
        assert_eq!(refusal_reason(b"denied"), None);
        assert_eq!(refusal_reason(br#"{"reason":""}"#), None);
        let long = format!(r#"{{"reason":"{}"}}"#, "a".repeat(500));
        assert_eq!(refusal_reason(long.as_bytes()).unwrap().len(), MAX_TEXT);
    }
}
