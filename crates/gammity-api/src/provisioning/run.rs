//! The provisioning runner: asks the `source.discover` or `stream.metadata` hook of each
//! source on its schedule (`refresh_s`) and on demand, keeps the last good answer in
//! `<data_dir>/provisioning/<source id>.json`, keeps the proposal of each source in step with
//! the running config and the answer, and applies proposals through the one mutation path
//! (`routes::mutate::run_as`, origin `provision`).
//!
//! - One fetch per source at a time (a "Run now" during a scheduled run waits for it and takes
//!   its result). The hook is called and the answer parsed outside every lock of the config
//!   store; parsing runs on the blocking pool.
//! - A failed run keeps the last good answer and shows the error; the next try follows the
//!   rhythm of a failed EPG download (30 s, 60 s, 120 s, ... up to `refresh_s`).
//! - The schedule runs on a node of its own, or on the controller of a cluster; "Run now" and
//!   "Apply" work on the node that is asked.
//! - Applying recomputes the proposal on the draft the store hands to the mutation, so a
//!   change made meanwhile is never overwritten. Items with a validation problem are skipped.
//! - `apply: "auto"` applies after each run as actor `hook:<source id>`, unless the guards of
//!   AD-H23 hold it back (more than `max_missing_pct` of the streams would go, an item has a
//!   problem, the whole answer is refused); a held or failed automatic apply leaves the
//!   proposal pending and raises `provisioning_pending` once per proposal. An automatic apply
//!   that does not end in an empty proposal stops and reports; later runs do not apply that
//!   proposal automatically again until it changes or an operator applies by hand.
//! - The host names of provisioned inputs are resolved when an answer is checked (with a short
//!   timeout); a name that resolves to a loopback, link-local, unspecified or multicast
//!   address, or does not resolve, skips its channel unless `allowed_hosts` lists that name
//!   exactly (a `*.suffix` pattern matches names, not the addresses they resolve to).
//! - The two source types differ only in their request, answer, proposal and guard
//!   ([`super::metadata`] for `metadata`); everything else here is shared.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::http::{Method, StatusCode};
use axum::response::Response;
use gammity_config::model::{
    Config, DiscoverSource, HookEndpoint, ProvisionApply, ProvisioningSource, WebhookEvent,
};
use gammity_config::{ConfigEvent, ConfigProblem, Draft, MutationError, VersionSource};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::answer::{self, Answer, Parsed};
use super::metadata;
use super::propose::{self, Action, Proposal};
use crate::ApiState;
use crate::audit::context::{Hint, RequestAudit};
use crate::audit::record::{AuditActor, Who};
use crate::dto::{
    ChangePlan, ProvisioningApplyResult, ProvisioningCounts, ProvisioningItem, ProvisioningRun,
    ProvisioningSourceStatus,
};
use crate::hooks::{CallOpts, HookAnswer, now_ms};
use crate::monitoring::{AlertEvent, rfc3339_utc};

/// The directory below `data_dir` that holds the last good answers.
pub const SUBDIR: &str = "provisioning";
/// How often a source loop looks again whether it is due (the controller can change, the
/// config can change `refresh_s`).
const POLL: Duration = Duration::from_secs(5);
/// First wait after a failed run; doubled per failure, never longer than `refresh_s`.
const RETRY_BASE_S: u64 = 30;
/// Items that are checked one by one when the validation of the whole proposal names no item.
const PER_ITEM_CHECKS: usize = 64;
/// Rounds of "validate everything, mark the items the problems name".
const ATTRIBUTION_ROUNDS: usize = 8;
/// How long one host name of a provisioned input may take to resolve.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long resolving all host names of one answer may take.
const RESOLVE_BUDGET: Duration = Duration::from_secs(10);
/// Host names resolved at once.
const RESOLVE_PARALLEL: usize = 16;
/// Most distinct host names of one answer that are resolved; channels naming others are
/// skipped.
const MAX_NAMES: usize = 1024;
/// The error code of a mutation whose draft is not the config its proposal was checked
/// against: [`apply_change`] checks the proposal again outside the store lock and retries.
const STALE: &str = "proposal_stale";

/// The provisioning sources of the running config with their state. One per process.
pub struct Registry {
    sources: Mutex<BTreeMap<String, Arc<Source>>>,
    /// Bumped whenever a state or a proposal changes (the WebSocket topic `provisioning`).
    changed: watch::Sender<u64>,
    started: AtomicBool,
    /// Test seam: after every apply, renames the stream of this channel key to a new name,
    /// so applying never ends in an empty proposal (the loop guard).
    #[cfg(test)]
    tamper: Mutex<Option<(String, u64)>>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            sources: Mutex::default(),
            changed: watch::channel(0).0,
            started: AtomicBool::new(false),
            #[cfg(test)]
            tamper: Mutex::default(),
        }
    }
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry")
            .field("sources", &self.lock().keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// One source.
struct Source {
    id: String,
    /// One fetch (and automatic apply) at a time.
    fetch: tokio::sync::Mutex<()>,
    /// One computation of the proposal at a time.
    compute: tokio::sync::Mutex<()>,
    state: Mutex<State>,
    cancel: CancellationToken,
}

#[derive(Default)]
struct State {
    /// The last good answer as received.
    stored: Option<Stored>,
    /// Bumped with every new answer.
    generation: u64,
    last_run: Option<RunRecord>,
    /// When the last run started (Unix ms); the schedule counts from it.
    last_attempt_ms: Option<u64>,
    last_success_ms: Option<u64>,
    /// Failed runs in a row.
    failures: u32,
    /// Why the last run failed.
    error: Option<String>,
    running: bool,
    /// Finished runs.
    runs: u64,
    /// The proposal of the current config and answer.
    computed: Option<Arc<Computed>>,
    /// Why the automatic apply waits, and for which proposal (fingerprint).
    held: Option<(u64, String)>,
    /// The proposal (fingerprint) an automatic apply left pending: the loop guard. Later runs
    /// do not apply it automatically; cleared when the proposal changes or on a manual apply.
    stopped: Option<u64>,
    /// The proposal `provisioning_pending` was last raised for.
    alerted: Option<u64>,
}

/// The last good answer.
struct Stored {
    raw: Arc<Vec<u8>>,
    /// The parsed answer and what it was parsed against (the parse looks at the hook
    /// endpoints and the source).
    parsed: Option<(ParseKey, Arc<Answer>)>,
}

type ParseKey = (Vec<HookEndpoint>, ProvisioningSource);

struct RunRecord {
    at_ms: u64,
    duration_ms: u64,
    result: &'static str,
}

/// The proposal of one source for one config and one answer.
pub(crate) struct Computed {
    config: Weak<Config>,
    generation: u64,
    /// The answer it was made from; `None` without a (usable) answer.
    pub(crate) answer: Option<Arc<Answer>>,
    /// Why the stored answer cannot be used with the running config.
    pub(crate) error: Option<String>,
    pub(crate) proposal: Proposal,
}

/// Why a route about a source cannot be served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SourceError {
    /// There is no source with that id in the running config.
    Unknown,
    /// The source is disabled.
    Disabled,
}

/// Who applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApplyMode {
    /// An operator (the actor of the request).
    Manual,
    /// The source itself after a run (actor `hook:<source id>`), with the guards of AD-H23.
    Auto,
}

/// What caused a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    Schedule,
    Manual,
}

impl Registry {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Arc<Source>>> {
        self.sources.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get(&self, id: &str) -> Option<Arc<Source>> {
        self.lock().get(id).cloned()
    }

    fn bump(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// A receiver that sees a new value whenever a source's state or proposal changed.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Brings the sources in line with the running config: new sources load their last good
    /// answer and start their loop, removed ones stop and lose their file.
    async fn sync(self: &Arc<Self>, api: &ApiState, cancel: &CancellationToken) {
        let config = api.config().config();
        let dir = dir_of(api, &config);
        let ids: Vec<String> = config
            .provisioning
            .sources
            .iter()
            .map(|s| s.id().to_owned())
            .collect();
        let gone: Vec<Arc<Source>> = {
            let mut sources = self.lock();
            let gone = sources
                .iter()
                .filter(|(id, _)| !ids.contains(id))
                .map(|(_, s)| Arc::clone(s))
                .collect();
            sources.retain(|id, _| ids.contains(id));
            gone
        };
        let mut changed = !gone.is_empty();
        for source in gone {
            source.cancel.cancel();
        }
        for id in &ids {
            if self.get(id).is_some() {
                continue;
            }
            let (path, wanted) = (dir.join(format!("{id}.json")), id.clone());
            let loaded = tokio::task::spawn_blocking(move || load(&path))
                .await
                .ok()
                .flatten();
            let mut state = State::default();
            if let Some((raw, modified_ms)) = loaded {
                state.stored = Some(Stored {
                    raw: Arc::new(raw),
                    parsed: None,
                });
                state.generation = 1;
                state.last_attempt_ms = Some(modified_ms);
                state.last_success_ms = Some(modified_ms);
            }
            let source = Arc::new(Source {
                id: wanted,
                fetch: tokio::sync::Mutex::new(()),
                compute: tokio::sync::Mutex::new(()),
                state: Mutex::new(state),
                cancel: cancel.child_token(),
            });
            self.lock().insert(id.clone(), Arc::clone(&source));
            changed = true;
            tokio::spawn(source_loop(api.clone(), Arc::clone(self), source));
        }
        // Files of sources that left the config (also while gammity was stopped).
        let _ = tokio::task::spawn_blocking(move || remove_strays(&dir, &ids)).await;
        if changed {
            self.bump();
        }
    }

    /// The proposal of source `id` for the running config, computed when the config or the
    /// answer changed since the last time.
    async fn computed(&self, api: &ApiState, source: &Source) -> Arc<Computed> {
        let _one = source.compute.lock().await;
        let config = api.config().config();
        let (raw, generation, parsed) = {
            let state = source.state();
            if let Some(c) = &state.computed
                && c.generation == state.generation
                && Weak::ptr_eq(&c.config, &Arc::downgrade(&config))
            {
                return Arc::clone(c);
            }
            let raw = state.stored.as_ref().map(|s| Arc::clone(&s.raw));
            let parsed = state.stored.as_ref().and_then(|s| s.parsed.clone());
            (raw, state.generation, parsed)
        };
        let parsed = match (parsed, &raw) {
            (Some(p), _) if Some(&p.0) == parse_key(&config, &source.id).as_ref() => Some(p),
            (_, Some(raw)) => parse_screened(&config, &source.id, raw).await,
            _ => None,
        };
        let id = source.id.clone();
        let task_config = Arc::clone(&config);
        let result = tokio::task::spawn_blocking(move || {
            compute(&task_config, &id, raw.as_deref().map(Vec::as_slice), parsed)
        })
        .await;
        let (computed, parsed) = match result {
            Ok(r) => r,
            Err(_) => (
                Computed {
                    config: Weak::new(),
                    generation,
                    answer: None,
                    error: Some("the proposal could not be computed".to_owned()),
                    proposal: Proposal::default(),
                },
                None,
            ),
        };
        let computed = Arc::new(Computed {
            config: Arc::downgrade(&config),
            generation,
            ..computed
        });
        let mut state = source.state();
        if state.generation == generation {
            if let (Some(stored), Some(parsed)) = (&mut state.stored, parsed) {
                stored.parsed = Some(parsed);
            }
            state.computed = Some(Arc::clone(&computed));
        }
        computed
    }

    /// The state of source `def` for the API (computing its proposal when needed).
    pub(crate) async fn status(
        &self,
        api: &ApiState,
        def: &ProvisioningSource,
    ) -> ProvisioningSourceStatus {
        let source = self.get(def.id());
        let computed = match &source {
            Some(s) => Some(self.computed(api, s).await),
            None => None,
        };
        Self::status_of(api, def, source.as_deref(), computed.as_deref())
    }

    /// The state of source `def` from what is known now: the last computed proposal, never a
    /// new one (for `/metrics`, which must not parse or validate on a scrape).
    pub(crate) fn cached_status(
        &self,
        api: &ApiState,
        def: &ProvisioningSource,
    ) -> ProvisioningSourceStatus {
        let source = self.get(def.id());
        let computed = source.as_ref().and_then(|s| s.state().computed.clone());
        Self::status_of(api, def, source.as_deref(), computed.as_deref())
    }

    fn status_of(
        api: &ApiState,
        def: &ProvisioningSource,
        source: Option<&Source>,
        computed: Option<&Computed>,
    ) -> ProvisioningSourceStatus {
        let at = |ms: u64| rfc3339_utc(UNIX_EPOCH + Duration::from_millis(ms));
        let schedules = schedules(api);
        let enabled = def.enabled();
        let mut status = ProvisioningSourceStatus {
            id: def.id().to_owned(),
            kind: def.kind().to_owned(),
            hook: def.hook().to_owned(),
            enabled,
            apply: match apply_of(def) {
                ProvisionApply::Review => "review",
                ProvisionApply::Auto => "auto",
            }
            .to_owned(),
            state: if enabled { "idle" } else { "disabled" }.to_owned(),
            last_run: None,
            last_success: None,
            next_run: None,
            error: None,
            held: None,
            has_answer: false,
            channels: 0,
            skipped: 0,
            skipped_reason: None,
            managed: 0,
            pending: ProvisioningCounts::default(),
        };
        let Some(source) = source else {
            return status;
        };
        let state = source.state();
        if enabled {
            if state.running {
                "running".clone_into(&mut status.state);
            } else if state.error.is_some() {
                "failing".clone_into(&mut status.state);
            } else if state.last_run.is_some() || state.stored.is_some() {
                "ok".clone_into(&mut status.state);
            }
        }
        status.last_run = state.last_run.as_ref().map(|r| ProvisioningRun {
            at: at(r.at_ms),
            duration_ms: r.duration_ms,
            result: r.result.to_owned(),
        });
        status.last_success = state.last_success_ms.map(at);
        if schedules {
            status.next_run = next_run_ms(def, &state).map(at);
        }
        status.has_answer = state.stored.is_some();
        status.error.clone_from(&state.error);
        if let Some(c) = computed {
            if status.error.is_none() {
                status.error = c.error.clone().or_else(|| c.proposal.error.clone());
            }
            if let Some(answer) = &c.answer {
                status.channels = answer.channels.len();
                status.skipped = answer.skipped.count;
                status
                    .skipped_reason
                    .clone_from(&answer.skipped.first_reason);
            }
            // A `metadata` answer's stream ids that are not covered are ignored and counted
            // with the skipped entries.
            if c.proposal.unknown > 0 {
                status.skipped += c.proposal.unknown;
                if status.skipped_reason.is_none() {
                    status.skipped_reason = c.proposal.first_unknown.as_ref().map(|id| {
                        format!(
                            "stream {id:?}: no such stream, or the source does not cover it \
                             ({} in all, ignored)",
                            c.proposal.unknown
                        )
                    });
                }
            }
            status.managed = c.proposal.managed;
            status.pending = counts(&c.proposal, |_| true);
            if let Some((fingerprint, reason)) = &state.held
                && *fingerprint == fingerprint_of(&c.proposal)
                && !c.proposal.is_empty()
            {
                status.held = Some(reason.clone());
            }
        }
        status
    }

    /// The proposal of source `id` for the running config.
    ///
    /// # Errors
    ///
    /// [`SourceError::Unknown`] when the running config has no such source.
    pub(crate) async fn proposal(
        &self,
        api: &ApiState,
        id: &str,
    ) -> Result<Arc<Computed>, SourceError> {
        let source = self.wait_for(api, id).await?;
        Ok(self.computed(api, &source).await)
    }

    /// The source `id` of the running config, waiting briefly for the registry to catch up
    /// with a config that was just changed.
    async fn wait_for(&self, api: &ApiState, id: &str) -> Result<Arc<Source>, SourceError> {
        for _ in 0..50 {
            if source_of(&api.config().config(), id).is_none() {
                return Err(SourceError::Unknown);
            }
            if let Some(source) = self.get(id) {
                return Ok(source);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err(SourceError::Unknown)
    }

    /// Asks the hook of source `id` now ("Run now"); returns when the run (and, with `apply:
    /// "auto"`, the automatic apply) is done.
    ///
    /// # Errors
    ///
    /// The source does not exist or is disabled.
    pub(crate) async fn run_now(&self, api: &ApiState, id: &str) -> Result<(), SourceError> {
        let source = self.wait_for(api, id).await?;
        if !source_of(&api.config().config(), id).is_some_and(ProvisioningSource::enabled) {
            return Err(SourceError::Disabled);
        }
        self.run(api, &source, Trigger::Manual).await;
        Ok(())
    }

    /// One run: ask the hook, keep a new answer, then apply automatically when the source
    /// says so.
    async fn run(&self, api: &ApiState, source: &Source, trigger: Trigger) {
        let asked = source.state().runs;
        let _one = source.fetch.lock().await;
        if trigger == Trigger::Manual && source.state().runs > asked {
            // A run ended while this one waited for it: that run is the answer.
            return;
        }
        let config = api.config().config();
        let Some(def) = source_of(&config, &source.id).cloned() else {
            return;
        };
        if !def.enabled() {
            return;
        }
        let etag = {
            let mut state = source.state();
            state.running = true;
            state.last_attempt_ms = Some(now_ms());
            state
                .stored
                .as_ref()
                .and_then(|s| s.parsed.as_ref())
                .and_then(|(_, a)| a.etag.clone())
        };
        self.bump();
        let started = Instant::now();
        let fetched = fetch(api, &config, &def, etag).await;
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let ok = fetched.is_ok();
        let result = match &fetched {
            Ok(Fetched::New { .. }) => "ok",
            Ok(Fetched::Unchanged) => "unchanged",
            Err(_) => "failed",
        };
        if let Ok(Fetched::New { raw, .. }) = &fetched
            && !source.cancel.is_cancelled()
        {
            let path = dir_of(api, &config).join(format!("{}.json", source.id));
            let bytes = Arc::clone(raw);
            let saved = tokio::task::spawn_blocking(move || save(&path, &bytes)).await;
            if !matches!(saved, Ok(Ok(()))) {
                tracing::warn!(
                    source = %source.id,
                    "the answer of the provisioning source could not be saved; it is kept in memory until gammity stops"
                );
            }
        }
        {
            let mut state = source.state();
            state.running = false;
            state.runs += 1;
            state.last_run = Some(RunRecord {
                at_ms: now_ms(),
                duration_ms,
                result,
            });
            match fetched {
                Ok(fetched) => {
                    state.failures = 0;
                    state.error = None;
                    state.last_success_ms = Some(now_ms());
                    if let Fetched::New { raw, answer } = fetched {
                        state.generation += 1;
                        state.stored = Some(Stored {
                            raw,
                            parsed: Some(((config.hooks.endpoints.clone(), def.clone()), answer)),
                        });
                    }
                }
                Err(error) => {
                    tracing::warn!(source = %source.id, "provisioning run failed: {error}");
                    state.failures = state.failures.saturating_add(1);
                    state.error = Some(error);
                }
            }
        }
        // The proposal of the new answer, for the status and the topic.
        let _ = self.computed(api, source).await;
        self.bump();
        if ok && apply_of(&def) == ProvisionApply::Auto {
            self.auto_apply(api, source, &def).await;
        }
    }

    /// The automatic apply after a run (AD-H23), as actor `hook:<source id>`.
    async fn auto_apply(&self, api: &ApiState, source: &Source, def: &ProvisioningSource) {
        let computed = self.computed(api, source).await;
        if computed.answer.is_none() || computed.proposal.is_empty() {
            let mut state = source.state();
            state.held = None;
            state.stopped = None;
            return;
        }
        let fingerprint = fingerprint_of(&computed.proposal);
        {
            let mut state = source.state();
            match state.stopped {
                // The loop guard stopped at this very proposal: it waits for review.
                Some(stopped) if stopped == fingerprint => return,
                Some(_) => state.stopped = None,
                None => {}
            }
        }
        if let Some(reason) = held(def, &computed.proposal) {
            self.hold(api, source, fingerprint, &reason);
            return;
        }
        let who = Who {
            actor: AuditActor::System,
            name: Some(format!("hook:{}", source.id)),
            role: None,
            ip: None,
        };
        let path = format!("/provisioning/{}/apply", source.id);
        let request = Arc::new(RequestAudit::new(
            who,
            Method::POST,
            "/provisioning/{id}/apply",
            &path,
        ));
        let mut outcome = None;
        // One retry when the config changed between reading its revision and the write.
        for _ in 0..2 {
            let revision = api.config().revision().as_str().to_owned();
            let response = crate::audit::context::scope(
                Arc::clone(&request),
                apply_change(api, &source.id, None, revision, ApplyMode::Auto),
            )
            .await;
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .unwrap_or(Value::Null);
            if status == StatusCode::CONFLICT && body["error"]["code"] == "revision_conflict" {
                outcome = Some(Err(error_text(&body)));
                continue;
            }
            outcome = Some(if status.is_success() {
                Ok(())
            } else {
                Err(error_text(&body))
            });
            break;
        }
        match outcome {
            Some(Ok(())) => {
                let after = self.computed(api, source).await;
                if after.proposal.is_empty() {
                    source.state().held = None;
                    self.bump();
                } else {
                    let reason = format!(
                        "applying the proposal automatically left {} item(s) pending; the \
                         automatic apply stopped, review the proposal",
                        after.proposal.items.len()
                    );
                    tracing::error!(source = %source.id, "{reason}");
                    let left = fingerprint_of(&after.proposal);
                    source.state().stopped = Some(left);
                    self.hold(api, source, left, &reason);
                }
            }
            Some(Err(error)) => {
                let reason = format!("the automatic apply failed: {error}");
                self.hold(api, source, fingerprint, &reason);
            }
            None => {}
        }
    }

    /// Leaves the proposal pending with `reason`; raises `provisioning_pending` once per
    /// proposal.
    fn hold(&self, api: &ApiState, source: &Source, fingerprint: u64, reason: &str) {
        let first = {
            let mut state = source.state();
            state.held = Some((fingerprint, reason.to_owned()));
            let first = state.alerted != Some(fingerprint);
            state.alerted = Some(fingerprint);
            first
        };
        self.bump();
        if !first {
            return;
        }
        tracing::warn!(source = %source.id, "provisioning proposal waits for review: {reason}");
        let mut event = AlertEvent::new(WebhookEvent::ProvisioningPending, "");
        event.input = Some(source.id.clone());
        event.reason = Some(reason.to_owned());
        api.hooks().publish_alert(event);
        api.audit().event(
            "provisioning.held",
            Some(&source.id),
            json!({ "source": source.id, "reason": reason }),
            true,
            None,
        );
    }
}

impl Source {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Starts the provisioning runner of `api` (once per process): the sources of the running
/// config and every later one, until `cancel`.
pub(crate) fn start(api: &ApiState, cancel: CancellationToken) {
    let registry = Arc::clone(api.provisioning());
    if registry.started.swap(true, Ordering::AcqRel) {
        return;
    }
    let api = api.clone();
    let mut events = api.config().subscribe();
    tokio::spawn(async move {
        registry.sync(&api, &cancel).await;
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                event = events.recv() => match event {
                    Ok(ConfigEvent::Changed { .. })
                    | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        registry.sync(&api, &cancel).await;
                        // The proposals of the new config, for the status and the topic.
                        let sources: Vec<Arc<Source>> =
                            registry.lock().values().cloned().collect();
                        for source in sources {
                            let _ = registry.computed(&api, &source).await;
                        }
                        registry.bump();
                    }
                    Ok(ConfigEvent::Invalid { .. }) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
            }
        }
        for source in registry.lock().values() {
            source.cancel.cancel();
        }
    });
}

/// The schedule of one source: runs when it is due on a node that runs the schedule.
async fn source_loop(api: ApiState, registry: Arc<Registry>, source: Arc<Source>) {
    loop {
        let wait = {
            let config = api.config().config();
            let Some(def) = source_of(&config, &source.id) else {
                return;
            };
            if schedules(&api) {
                let state = source.state();
                next_run_ms(def, &state).map(|at| at.saturating_sub(now_ms()))
            } else {
                None
            }
        };
        if wait == Some(0) {
            registry.run(&api, &source, Trigger::Schedule).await;
            continue;
        }
        let nap = wait.map_or(POLL, |ms| Duration::from_millis(ms).min(POLL));
        tokio::select! {
            () = source.cancel.cancelled() => return,
            () = tokio::time::sleep(nap) => {}
        }
    }
}

/// Whether this node runs the schedule: alone always, in a cluster only the controller.
pub(crate) fn schedules(api: &ApiState) -> bool {
    api.cluster()
        .is_none_or(|c| c.controller().controller_term().is_some())
}

/// When source `def` is due next (Unix ms); `None` when it has no schedule.
fn next_run_ms(def: &ProvisioningSource, state: &State) -> Option<u64> {
    let refresh_s = refresh_s_of(def);
    if !def.enabled() || refresh_s == 0 {
        return None;
    }
    let refresh = Duration::from_secs(u64::from(refresh_s));
    let Some(last) = state.last_attempt_ms else {
        return Some(0);
    };
    if state.running {
        return None;
    }
    let wait = if state.failures > 0 {
        retry_delay(state.failures, refresh)
    } else {
        refresh
    };
    Some(last.saturating_add(u64::try_from(wait.as_millis()).unwrap_or(u64::MAX)))
}

/// Wait before retrying after `failures` failures in a row: 30 s, 60 s, 120 s, ... but never
/// longer than the refresh interval (the rhythm of a failed EPG download).
fn retry_delay(failures: u32, refresh: Duration) -> Duration {
    let shift = failures.saturating_sub(1).min(16);
    Duration::from_secs(RETRY_BASE_S.saturating_mul(1u64 << shift)).min(refresh)
}

/// The `discover` source `id` of `config`.
#[cfg(test)]
fn discover<'a>(config: &'a Config, id: &str) -> Option<&'a DiscoverSource> {
    config.provisioning.sources.iter().find_map(|s| match s {
        ProvisioningSource::Discover(d) => (d.id == id).then_some(d),
        ProvisioningSource::Metadata(_) => None,
    })
}

/// The source `id` of `config`, of either type.
pub(crate) fn source_of<'a>(config: &'a Config, id: &str) -> Option<&'a ProvisioningSource> {
    config.provisioning.sources.iter().find(|s| s.id() == id)
}

/// `refresh_s` of a source.
fn refresh_s_of(def: &ProvisioningSource) -> u32 {
    match def {
        ProvisioningSource::Discover(d) => d.refresh_s,
        ProvisioningSource::Metadata(m) => m.refresh_s,
    }
}

/// How a source's proposals are applied (`metadata`: `auto` unless it says otherwise).
fn apply_of(def: &ProvisioningSource) -> ProvisionApply {
    match def {
        ProvisioningSource::Discover(d) => d.apply,
        ProvisioningSource::Metadata(m) => m.apply(),
    }
}

/// The `allowed_hosts` of the hook endpoint of `def` (empty when it has none).
fn allowed_hosts_of<'a>(config: &'a Config, def: &ProvisioningSource) -> &'a [String] {
    config
        .hooks
        .endpoints
        .iter()
        .find(|e| e.id() == def.hook())
        .map(HookEndpoint::allowed_hosts)
        .unwrap_or_default()
}

/// Parses an answer of the hook of `def` (blocking).
fn parse_answer(bytes: &[u8], config: &Config, def: &ProvisioningSource) -> Result<Parsed, String> {
    match def {
        ProvisioningSource::Discover(d) => answer::parse(bytes, config, d),
        ProvisioningSource::Metadata(_) => metadata::parse(bytes),
    }
}

/// The proposal of `def` for `config` and `answer`, its problems not yet filled in.
fn propose_of(config: &Config, def: &ProvisioningSource, answer: &Answer) -> Proposal {
    match def {
        ProvisioningSource::Discover(d) => propose::propose(config, d, answer),
        ProvisioningSource::Metadata(m) => metadata::propose(config, m, answer),
    }
}

/// How many streams `def` manages (a `metadata` source: covers).
fn managed_of(config: &Config, def: &ProvisioningSource) -> usize {
    match def {
        ProvisioningSource::Discover(d) => propose::known_keys(config, d).len(),
        ProvisioningSource::Metadata(m) => metadata::covered(config, m).len(),
    }
}

/// Why an automatic apply of `proposal` must wait for review; `None`: it may go.
fn held(def: &ProvisioningSource, proposal: &Proposal) -> Option<String> {
    match def {
        ProvisioningSource::Discover(d) => held_reason(d, proposal),
        ProvisioningSource::Metadata(_) => metadata::held_reason(proposal),
    }
}

/// The directory of the last good answers.
fn dir_of(api: &ApiState, config: &Config) -> PathBuf {
    gammity_config::data_dir(config, api.config().path()).join(SUBDIR)
}

/// The request fields of `source.discover` (the common fields are added by the caller).
#[must_use]
pub(crate) fn request_fields(config: &Config, def: &DiscoverSource, etag: Option<&str>) -> Value {
    json!({
        "source": def.id,
        "params": def.params,
        "etag": etag,
        "known": propose::known_keys(config, def),
    })
}

/// The request fields of the hook of `def`.
fn request_fields_of(config: &Config, def: &ProvisioningSource, etag: Option<&str>) -> Value {
    match def {
        ProvisioningSource::Discover(d) => request_fields(config, d, etag),
        ProvisioningSource::Metadata(m) => metadata::request_fields(config, m, etag),
    }
}

/// What a fetch brought.
enum Fetched {
    /// A new answer (the bytes as received and the parsed answer).
    New {
        raw: Arc<Vec<u8>>,
        answer: Arc<Answer>,
    },
    /// The hook keeps its last list.
    Unchanged,
}

/// Asks the hook of `def` and parses its answer on the blocking pool.
async fn fetch(
    api: &ApiState,
    config: &Arc<Config>,
    def: &ProvisioningSource,
    etag: Option<String>,
) -> Result<Fetched, String> {
    let hook = def.hook();
    let Some(endpoint) = config.hooks.endpoints.iter().find(|e| e.id() == hook) else {
        return Err(format!("there is no hook {hook:?}"));
    };
    match (def, endpoint) {
        (ProvisioningSource::Discover(_), HookEndpoint::SourceDiscover(_))
        | (ProvisioningSource::Metadata(_), HookEndpoint::StreamMetadata(_)) => {}
        (ProvisioningSource::Discover(_), _) => {
            return Err(format!("hook {hook:?} does not deliver channel lists"));
        }
        (ProvisioningSource::Metadata(_), _) => {
            return Err(format!("hook {hook:?} does not deliver stream metadata"));
        }
    }
    if !endpoint.enabled() {
        return Err(format!("hook {hook:?} is disabled"));
    }
    let caller = api
        .hooks()
        .get(config, hook)
        .ok_or_else(|| format!("there is no hook {hook:?}"))?;
    let fields = request_fields_of(config, def, etag.as_deref());
    match caller.call(&fields, CallOpts::discover()).await {
        Ok(HookAnswer::NoOpinion) => Ok(Fetched::Unchanged),
        Ok(HookAnswer::Refused { status, reason }) => Err(match reason {
            Some(reason) => format!("the hook refused (HTTP {status}): {reason}"),
            None => format!("the hook refused (HTTP {status})"),
        }),
        Err(failure) => Err(format!("hook {hook}: {failure}")),
        Ok(HookAnswer::Answer(bytes)) => {
            let (task_config, task_def) = (Arc::clone(config), def.clone());
            let parsed = tokio::task::spawn_blocking(move || {
                parse_answer(&bytes, &task_config, &task_def).map(|p| (bytes, p))
            })
            .await
            .map_err(|_| "the answer could not be parsed".to_owned())?;
            match parsed {
                Ok((_, Parsed::Unchanged)) => Ok(Fetched::Unchanged),
                Ok((bytes, Parsed::Answer(mut answer))) => {
                    screen(&mut answer, allowed_hosts_of(config, def)).await;
                    Ok(Fetched::New {
                        raw: Arc::new(bytes),
                        answer: Arc::new(answer),
                    })
                }
                Err(why) => Err(format!("the answer cannot be used: {why}")),
            }
        }
    }
}

/// The proposal of source `id` in `config` from the stored answer (blocking: parses when the
/// cached parse does not fit the config).
fn compute(
    config: &Config,
    id: &str,
    raw: Option<&[u8]>,
    parsed: Option<(ParseKey, Arc<Answer>)>,
) -> (Computed, Option<(ParseKey, Arc<Answer>)>) {
    let empty = |error: Option<String>, managed: usize| Computed {
        config: Weak::new(),
        generation: 0,
        answer: None,
        error,
        proposal: Proposal {
            source: id.to_owned(),
            managed,
            ..Proposal::default()
        },
    };
    let Some(def) = source_of(config, id) else {
        return (empty(None, 0), None);
    };
    let managed = managed_of(config, def);
    let Some(raw) = raw else {
        return (empty(None, managed), None);
    };
    let key: ParseKey = (config.hooks.endpoints.clone(), def.clone());
    let answer = match parsed {
        Some((k, a)) if k == key => a,
        // Parsed here only without a runtime to resolve host names (tests): unlisted names
        // count as unresolved, so their channels are skipped.
        _ => match parse_answer(raw, config, def) {
            Ok(Parsed::Answer(mut a)) => {
                answer::screen_names(&mut a, allowed_hosts_of(config, def), &BTreeMap::new());
                Arc::new(a)
            }
            Ok(Parsed::Unchanged) => return (empty(None, managed), None),
            Err(why) => {
                return (
                    empty(
                        Some(format!(
                            "the last answer cannot be used with this config: {why}"
                        )),
                        managed,
                    ),
                    None,
                );
            }
        },
    };
    let mut proposal = propose_of(config, def, &answer);
    fill_problems(config, &mut proposal);
    (
        Computed {
            config: Weak::new(),
            generation: 0,
            answer: Some(Arc::clone(&answer)),
            error: None,
            proposal,
        },
        Some((key, answer)),
    )
}

/// What a parse of source `id` in `config` depends on.
fn parse_key(config: &Config, id: &str) -> Option<ParseKey> {
    source_of(config, id).map(|d| (config.hooks.endpoints.clone(), d.clone()))
}

/// Parses the stored answer of source `id` for `config` on the blocking pool and screens the
/// host names of its inputs; `None` when it is not a usable answer ([`compute`] says why).
async fn parse_screened(
    config: &Arc<Config>,
    id: &str,
    raw: &Arc<Vec<u8>>,
) -> Option<(ParseKey, Arc<Answer>)> {
    let key = parse_key(config, id)?;
    let (task_config, def, bytes) = (Arc::clone(config), key.1.clone(), Arc::clone(raw));
    let parsed = tokio::task::spawn_blocking(move || parse_answer(&bytes, &task_config, &def))
        .await
        .ok()?;
    let Ok(Parsed::Answer(mut answer)) = parsed else {
        return None;
    };
    screen(&mut answer, allowed_hosts_of(config, &key.1)).await;
    Some((key, Arc::new(answer)))
}

/// Resolves the host names of the inputs of `answer` that `allowed_hosts` does not list and
/// skips the channels whose names point at an internal address or do not resolve.
async fn screen(answer: &mut Answer, allowed_hosts: &[String]) {
    screen_report(answer, allowed_hosts).await;
}

/// [`screen`], returning the host names that were refused with the reason of each (sorted by
/// name), for `POST /hooks/test`.
pub(crate) async fn screen_report(
    answer: &mut Answer,
    allowed_hosts: &[String],
) -> Vec<(String, answer::NameRefusal)> {
    let names = answer::names_to_resolve(answer, allowed_hosts);
    if names.is_empty() {
        return Vec::new();
    }
    let resolved = resolve_names(names).await;
    answer::screen_names(answer, allowed_hosts, &resolved);
    resolved
        .iter()
        .filter_map(|(name, ips)| answer::name_refusal(Some(ips)).map(|why| (name.clone(), why)))
        .collect()
}

/// Resolves `names`, [`RESOLVE_PARALLEL`] at a time, each within [`RESOLVE_TIMEOUT`] and all
/// within [`RESOLVE_BUDGET`]; a name that fails, times out, or is beyond [`MAX_NAMES`] is
/// `None` (so a hostile answer cannot hold a run up).
async fn resolve_names(names: BTreeSet<String>) -> BTreeMap<String, Option<Vec<IpAddr>>> {
    use futures_util::StreamExt;

    let mut out: BTreeMap<String, Option<Vec<IpAddr>>> =
        names.iter().map(|n| (n.clone(), None)).collect();
    let lookups = futures_util::stream::iter(names.into_iter().take(MAX_NAMES))
        .map(|name| async move {
            let ips =
                tokio::time::timeout(RESOLVE_TIMEOUT, tokio::net::lookup_host((name.as_str(), 0)))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .map(|addrs| addrs.map(|a| a.ip()).collect::<Vec<_>>());
            (name, ips)
        })
        .buffer_unordered(RESOLVE_PARALLEL);
    let collect = async {
        let mut lookups = std::pin::pin!(lookups);
        while let Some((name, ips)) = lookups.next().await {
            out.insert(name, ips);
        }
    };
    let _ = tokio::time::timeout(RESOLVE_BUDGET, collect).await;
    out
}

/// Fills [`propose::Item::problems`]: applies the proposal to a copy of `config` and
/// validates it; the problems of a stream go to the item of that stream. When the problems
/// name no item, the items are checked one by one (the first [`PER_ITEM_CHECKS`]; the rest
/// get the problem of the whole change).
pub(crate) fn fill_problems(config: &Config, proposal: &mut Proposal) {
    if proposal.items.is_empty() {
        return;
    }
    let source = proposal.source.clone();
    for _ in 0..ATTRIBUTION_ROUNDS {
        let mut draft = config.clone();
        propose::apply(&mut draft, proposal, None);
        let keys: Vec<Option<String>> = draft
            .streams
            .iter()
            .map(|s| {
                if proposal.metadata {
                    // The items of a `metadata` proposal are keyed by stream id.
                    return Some(s.id.clone());
                }
                s.provisioned
                    .as_ref()
                    .filter(|p| p.source == source)
                    .map(|p| p.key.clone())
            })
            .collect();
        let problems = match gammity_config::load::finish(draft) {
            Ok(_) => return,
            Err(e) => ConfigProblem::from_error(&e),
        };
        let mut named = false;
        for problem in &problems {
            let Some((index, rest)) = stream_index(&problem.path) else {
                continue;
            };
            let Some(Some(key)) = keys.get(index) else {
                continue;
            };
            if let Some(item) = proposal
                .items
                .iter_mut()
                .find(|i| &i.key == key && i.problems.is_empty() && changes_stream(i.action))
            {
                item.problems.push(text_of(rest, &problem.message));
                named = true;
            }
        }
        if !named {
            check_one_by_one(config, proposal, &problems);
            return;
        }
    }
    // Still not valid after the rounds: check the rest one by one.
    let mut draft = config.clone();
    propose::apply(&mut draft, proposal, None);
    if let Err(e) = gammity_config::load::finish(draft) {
        check_one_by_one(config, proposal, &ConfigProblem::from_error(&e));
    }
}

/// Validates each remaining item alone; items beyond [`PER_ITEM_CHECKS`] get `whole`.
fn check_one_by_one(config: &Config, proposal: &mut Proposal, whole: &[ConfigProblem]) {
    let pending: Vec<usize> = proposal
        .items
        .iter()
        .enumerate()
        .filter(|(_, i)| i.problems.is_empty())
        .map(|(n, _)| n)
        .collect();
    for (checked, n) in pending.into_iter().enumerate() {
        if checked >= PER_ITEM_CHECKS {
            let first = whole.first().map_or_else(
                || "the change does not validate".to_owned(),
                |p| format!("the change does not validate: {p}"),
            );
            proposal.items[n].problems.push(first);
            continue;
        }
        let key = [proposal.items[n].key.clone()];
        let mut draft = config.clone();
        propose::apply(&mut draft, proposal, Some(&key));
        if let Err(e) = gammity_config::load::finish(draft) {
            proposal.items[n].problems = ConfigProblem::from_error(&e)
                .iter()
                .map(|p| match stream_index(&p.path) {
                    Some((_, rest)) => text_of(rest, &p.message),
                    None => p.to_string(),
                })
                .collect();
        }
    }
}

/// Whether an item of `action` leaves a stream that is validated.
fn changes_stream(action: Action) -> bool {
    matches!(action, Action::Add | Action::Update | Action::Enable)
}

/// `streams[3].outputs[0].port` -> `(3, "outputs[0].port")`.
fn stream_index(path: &str) -> Option<(usize, &str)> {
    let rest = path.strip_prefix("streams[")?;
    let (index, rest) = rest.split_once(']')?;
    Some((index.parse().ok()?, rest.trim_start_matches('.')))
}

/// A problem as an item shows it: the path inside the stream and the message.
fn text_of(rest: &str, message: &str) -> String {
    if rest.is_empty() {
        message.to_owned()
    } else {
        format!("{rest}: {message}")
    }
}

/// Why an automatic apply of `proposal` must wait for review (AD-H23); `None`: it may go.
fn held_reason(def: &DiscoverSource, proposal: &Proposal) -> Option<String> {
    if let Some(error) = &proposal.error {
        return Some(error.clone());
    }
    let bad: Vec<&propose::Item> = proposal
        .items
        .iter()
        .filter(|i| !i.problems.is_empty())
        .collect();
    if let Some(first) = bad.first() {
        return Some(format!(
            "{} item(s) cannot be applied; the first, channel {:?}: {}",
            bad.len(),
            first.key,
            first.problems.join("; ")
        ));
    }
    let pct = proposal.missing_pct();
    if pct > def.max_missing_pct {
        let gone = proposal.count(Action::Disable) + proposal.count(Action::Remove);
        return Some(format!(
            "the proposal would disable or remove {gone} of the {} streams of this source \
             ({pct}%), more than max_missing_pct ({}%)",
            proposal.managed, def.max_missing_pct
        ));
    }
    None
}

/// A fingerprint of what a proposal does (to raise its alert once).
fn fingerprint_of(proposal: &Proposal) -> u64 {
    let mut h = DefaultHasher::new();
    proposal.error.hash(&mut h);
    for item in &proposal.items {
        item.key.hash(&mut h);
        item.action.as_str().hash(&mut h);
        item.stream.hash(&mut h);
        item.changes.hash(&mut h);
        item.problems.hash(&mut h);
    }
    h.finish()
}

/// The items of `proposal` that `selected` keeps, by action.
pub(crate) fn counts(
    proposal: &Proposal,
    selected: impl Fn(&propose::Item) -> bool,
) -> ProvisioningCounts {
    let mut c = ProvisioningCounts::default();
    for item in proposal.items.iter().filter(|i| selected(i)) {
        match item.action {
            Action::Add => c.add += 1,
            Action::Update => c.update += 1,
            Action::Enable => c.enable += 1,
            Action::Disable => c.disable += 1,
            Action::Remove => c.remove += 1,
        }
        if !item.problems.is_empty() {
            c.problems += 1;
        }
    }
    c
}

/// An item for the API.
pub(crate) fn item_dto(item: &propose::Item) -> ProvisioningItem {
    ProvisioningItem {
        key: item.key.clone(),
        action: item.action.as_str().to_owned(),
        stream: item.stream.clone(),
        changes: item.changes.clone(),
        problems: item.problems.clone(),
    }
}

/// The message of an error envelope, with its first detail.
fn error_text(body: &Value) -> String {
    let message = body["error"]["message"]
        .as_str()
        .unwrap_or("the change was refused");
    match body["error"]["details"].get(0) {
        Some(d) => {
            let path = d["path"].as_str().unwrap_or("");
            let detail = d["message"].as_str().unwrap_or("");
            if path.is_empty() {
                format!("{message} ({detail})")
            } else {
                format!("{message} ({path}: {detail})")
            }
        }
        None => message.to_owned(),
    }
}

/// A proposal with its problems filled in (outside the store lock), and the config it was
/// checked against.
#[derive(Clone)]
pub(crate) struct Prepared {
    pub(crate) config: Arc<Config>,
    pub(crate) proposal: Proposal,
}

impl Prepared {
    /// The prepared proposal of `computed`, when its config is still alive and it was made
    /// from `answer`.
    fn of(computed: &Computed, answer: &Arc<Answer>) -> Option<Self> {
        let config = computed.config.upgrade()?;
        let same = computed
            .answer
            .as_ref()
            .is_some_and(|a| Arc::ptr_eq(a, answer));
        (same && computed.error.is_none()).then(|| Self {
            config,
            proposal: computed.proposal.clone(),
        })
    }
}

/// The mutation that applies the proposal of source `id` (from `answer`) to a draft, `keys`
/// selects, items with problems are skipped. The problems are found outside the store lock:
/// `prepared` carries them for the config it was checked against. Inside the lock the draft
/// is only compared with that config; when it differs (or nothing was prepared), the
/// proposal is computed again on the draft and the whole of it validated once: when that
/// fails the mutation is refused with [`STALE`] so the caller can prepare again. With
/// [`ApplyMode::Auto`] the guards of AD-H23 are checked again. `out` gets what was applied;
/// `request` (the audit context of the change) gets the counts.
pub(crate) fn mutation(
    id: String,
    answer: Arc<Answer>,
    prepared: Option<Prepared>,
    keys: Option<Vec<String>>,
    mode: ApplyMode,
    request: Option<Arc<RequestAudit>>,
    out: Arc<Mutex<Option<ProvisioningApplyResult>>>,
) -> impl FnOnce(&mut Draft) -> Result<(), MutationError> + Send + 'static {
    move |draft: &mut Draft| {
        let (proposal, hook) = {
            let config: &Config = draft;
            let Some(def) = source_of(config, &id) else {
                return Err(MutationError::rejected(
                    404,
                    "not_found",
                    format!("there is no provisioning source {id:?}"),
                ));
            };
            if !def.enabled() {
                return Err(MutationError::rejected(
                    409,
                    "source_disabled",
                    format!("provisioning source {id:?} is disabled"),
                ));
            }
            let proposal = match prepared {
                Some(p) if *p.config == *config => p.proposal,
                _ => {
                    let proposal = propose_of(config, def, &answer);
                    if proposal.error.is_none() && !validates(config, &proposal) {
                        return Err(MutationError::rejected(
                            409,
                            STALE,
                            "the config changed while the proposal was being checked; apply \
                             again"
                                .to_owned(),
                        ));
                    }
                    proposal
                }
            };
            if let Some(error) = &proposal.error {
                return Err(MutationError::rejected(
                    409,
                    "provisioning_refused",
                    error.clone(),
                ));
            }
            if mode == ApplyMode::Auto
                && let Some(reason) = held(def, &proposal)
            {
                return Err(MutationError::rejected(409, "provisioning_held", reason));
            }
            (proposal, def.hook().to_owned())
        };
        let selected = |i: &propose::Item| keys.as_ref().is_none_or(|k| k.contains(&i.key));
        let applied = counts(&proposal, |i| selected(i) && i.problems.is_empty());
        let skipped: Vec<ProvisioningItem> = proposal
            .items
            .iter()
            .filter(|i| selected(i) && !i.problems.is_empty())
            .map(item_dto)
            .collect();
        if let Some(request) = &request {
            request.set_hint(Hint {
                action: None,
                target: Some(id.clone()),
                detail: Some(json!({
                    "source": id,
                    "hook": hook,
                    "origin": "provision",
                    "items": applied,
                    "skipped": skipped.len(),
                })),
            });
        }
        propose::apply(draft, &proposal, keys.as_deref());
        *out.lock().unwrap_or_else(PoisonError::into_inner) = Some(ProvisioningApplyResult {
            source: id,
            applied,
            skipped,
        });
        Ok(())
    }
}

/// Whether applying all of `proposal` to `config` gives a valid config (one validation).
fn validates(config: &Config, proposal: &Proposal) -> bool {
    let mut draft = config.clone();
    propose::apply(&mut draft, proposal, None);
    gammity_config::load::finish(draft).is_ok()
}

/// Applies the proposal of source `id` (all items, or `keys`) as one config change based on
/// `revision`: the usual `{ ok, data, revision, plan }`, or the usual error envelope.
pub(crate) async fn apply_change(
    api: &ApiState,
    id: &str,
    keys: Option<Vec<String>>,
    revision: String,
    mode: ApplyMode,
) -> Response {
    let registry = Arc::clone(api.provisioning());
    let mut tries = 0;
    let response = loop {
        tries += 1;
        // The proposal with its problems, for the running config, computed outside the
        // store lock.
        let computed = match registry.proposal(api, id).await {
            Ok(c) => c,
            Err(_) => {
                return crate::router::fail(
                    StatusCode::NOT_FOUND,
                    "not_found",
                    &format!("there is no provisioning source {id:?}"),
                    &[],
                );
            }
        };
        let Some(answer) = computed.answer.clone() else {
            return crate::router::fail(
                StatusCode::CONFLICT,
                "no_answer",
                &computed
                    .error
                    .clone()
                    .unwrap_or_else(|| "the source has no answer yet: run it first".to_owned()),
                &[],
            );
        };
        let prepared = Prepared::of(&computed, &answer);
        let out: Arc<Mutex<Option<ProvisioningApplyResult>>> = Arc::default();
        let data = Arc::clone(&out);
        let mutate = mutation(
            id.to_owned(),
            answer,
            prepared,
            keys.clone(),
            mode,
            crate::audit::context::current(),
            out,
        );
        #[cfg(test)]
        let mutate = {
            let tamper = registry
                .tamper
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_mut()
                .map(|(key, n)| {
                    *n += 1;
                    (key.clone(), *n)
                });
            move |draft: &mut Draft| {
                mutate(draft)?;
                if let Some((key, n)) = tamper
                    && let Some(stream) = draft
                        .streams
                        .iter_mut()
                        .find(|s| s.provisioned.as_ref().is_some_and(|p| p.key == key))
                {
                    stream.name = Some(format!("tampered {n}"));
                }
                Ok(())
            }
        };
        let response = crate::routes::mutate::run_as(
            api,
            VersionSource::Provision,
            revision.clone(),
            mutate,
            move |_| data.lock().unwrap_or_else(PoisonError::into_inner).take(),
            None,
        )
        .await;
        if tries < 2 && response.status() == StatusCode::CONFLICT {
            let (parts, body) = response.into_parts();
            let bytes = axum::body::to_bytes(body, 1024 * 1024)
                .await
                .unwrap_or_default();
            let stale =
                serde_json::from_slice::<Value>(&bytes).is_ok_and(|v| v["error"]["code"] == STALE);
            if stale {
                continue;
            }
            break Response::from_parts(parts, axum::body::Body::from(bytes));
        }
        break response;
    };
    if mode == ApplyMode::Manual
        && response.status().is_success()
        && let Some(source) = registry.get(id)
    {
        // An operator applied: the automatic apply may try again.
        let mut state = source.state();
        state.stopped = None;
        state.held = None;
    }
    // The proposal of the new config, for the status and the topic.
    if let Some(source) = registry.get(id) {
        let _ = registry.computed(api, &source).await;
    }
    registry.bump();
    response
}

/// The change plan of applying the proposal of source `id` (all items, or `keys`) to the
/// running config; the `config.validate` hooks are not asked.
#[allow(
    clippy::result_large_err,
    reason = "the error is a ready HTTP response handed straight back to axum"
)]
pub(crate) async fn plan(
    api: &ApiState,
    id: &str,
    answer: Option<Arc<Answer>>,
    keys: Option<Vec<String>>,
) -> Result<ChangePlan, Response> {
    let prepared = match &answer {
        Some(answer) => api
            .provisioning()
            .proposal(api, id)
            .await
            .ok()
            .and_then(|c| Prepared::of(&c, answer)),
        None => None,
    };
    let id = id.to_owned();
    let out = Arc::default();
    crate::routes::mutate::plan_result(
        api,
        VersionSource::Provision,
        None,
        move |draft: &mut Draft| match answer {
            Some(answer) => {
                mutation(id, answer, prepared, keys, ApplyMode::Manual, None, out)(draft)
            }
            None => Ok(()),
        },
        None,
        false,
    )
    .await
}

/// Reads the last good answer of a source: the bytes and when they were written (Unix ms).
fn load(path: &Path) -> Option<(Vec<u8>, u64)> {
    let raw = std::fs::read(path).ok()?;
    let modified = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or_else(|_| SystemTime::now());
    let ms = modified
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    Some((raw, ms))
}

/// Writes the last good answer atomically, readable by the owner only.
fn save(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        crate::tls_material::create_private_dir(dir)?;
    }
    crate::tls_material::write_private(path, bytes)
}

/// Removes the answers of sources that are not in `ids`.
fn remove_strays(dir: &Path, ids: &[String]) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".json")) else {
            continue;
        };
        if !ids.iter().any(|id| id == stem) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_delay_backs_off_up_to_the_refresh_interval() {
        let refresh = Duration::from_secs(600);
        assert_eq!(retry_delay(1, refresh), Duration::from_secs(30));
        assert_eq!(retry_delay(2, refresh), Duration::from_secs(60));
        assert_eq!(retry_delay(5, refresh), Duration::from_secs(480));
        assert_eq!(retry_delay(6, refresh), refresh);
    }

    fn config(template_outputs: &Value, streams: usize, max_missing_pct: u32) -> Config {
        let mut list = vec![json!({ "id": "tpl", "enabled": false, "inputs": [],
            "outputs": template_outputs })];
        for n in 0..streams {
            list.push(json!({ "id": format!("a-old{n}"), "inputs": [
                { "type": "hls", "id": "main", "url": format!("https://o.example.net/{n}.m3u8") }
            ], "provisioned": { "source": "prov", "key": format!("old{n}") } }));
        }
        serde_json::from_value(json!({
            "version": 1,
            "hooks": { "endpoints": [{ "type": "source_discover", "id": "channels",
                "url": "https://hook.example.net/d",
                "allowed_hosts": ["*.example.net", "o.example.net"] }] },
            "provisioning": { "sources": [{ "type": "discover", "id": "prov", "hook": "channels",
                "template": "tpl", "id_prefix": "a-", "max_missing_pct": max_missing_pct }] },
            "streams": list
        }))
        .expect("config")
    }

    fn proposal_of(c: &Config, keys: &[&str]) -> Proposal {
        let channels: Vec<Value> = keys
            .iter()
            .map(|k| {
                json!({ "key": k, "inputs": [
                { "type": "hls", "id": "main", "url": format!("https://o.example.net/{k}.m3u8") }
            ] })
            })
            .collect();
        let body = json!({ "complete": true, "channels": channels }).to_string();
        let (computed, _) = compute(c, "prov", Some(body.as_bytes()), None);
        assert!(computed.error.is_none(), "{:?}", computed.error);
        computed.proposal
    }

    #[test]
    fn valid_items_have_no_problems_and_may_go() {
        let c = config(&json!([]), 0, 20);
        let p = proposal_of(&c, &["news", "sport"]);
        assert_eq!(p.items.len(), 2);
        assert!(p.items.iter().all(|i| i.problems.is_empty()));
        let def = discover(&c, "prov").expect("source");
        assert_eq!(held_reason(def, &p), None);
    }

    #[test]
    fn a_stream_that_does_not_validate_marks_its_item() {
        // Every copy of the template sends to the same UDP destination: each add conflicts.
        let outputs = json!([{ "type": "udp", "id": "out", "address": "239.1.1.1", "port": 1234 }]);
        let c = config(&outputs, 0, 20);
        let p = proposal_of(&c, &["news", "sport"]);
        assert!(
            p.items
                .iter()
                .all(|i| i.problems.iter().any(|m| m.contains("already used"))),
            "{:?}",
            p.items
        );
        let def = discover(&c, "prov").expect("source");
        let reason = held_reason(def, &p).expect("held");
        assert!(reason.contains("2 item(s) cannot be applied"), "{reason}");
        // Applying skips items with problems: nothing changes.
        let mut next = c.clone();
        propose::apply(&mut next, &p, None);
        assert_eq!(next.streams.len(), c.streams.len());
    }

    #[test]
    fn the_missing_share_guard_holds_an_automatic_apply() {
        // Four managed streams, the answer keeps one: 75 % would be disabled.
        let c = config(&json!([]), 4, 20);
        let p = proposal_of(&c, &["old0"]);
        assert_eq!(p.count(Action::Disable), 3);
        let def = discover(&c, "prov").expect("source");
        let reason = held_reason(def, &p).expect("held");
        assert!(reason.contains("(75%)"), "{reason}");
        let c = config(&json!([]), 4, 80);
        let def = discover(&c, "prov").expect("source");
        assert_eq!(held_reason(def, &proposal_of(&c, &["old0"])), None);
    }

    #[test]
    fn the_mutation_applies_the_selection_and_reports_it() {
        let c = config(&json!([]), 0, 20);
        let body = json!({ "complete": true, "channels": [
            { "key": "news", "inputs": [{ "type": "hls", "id": "m", "url": "https://o.example.net/n.m3u8" }] },
            { "key": "sport", "inputs": [{ "type": "hls", "id": "m", "url": "https://o.example.net/s.m3u8" }] }
        ] })
        .to_string();
        let (computed, _) = compute(&c, "prov", Some(body.as_bytes()), None);
        let answer = computed.answer.expect("answer");
        let out: Arc<Mutex<Option<ProvisioningApplyResult>>> = Arc::default();
        let mut draft = Draft::canonical(c.clone());
        mutation(
            "prov".to_owned(),
            Arc::clone(&answer),
            None,
            Some(vec!["sport".to_owned()]),
            ApplyMode::Manual,
            None,
            Arc::clone(&out),
        )(&mut draft)
        .expect("applied");
        let ids: Vec<&str> = draft.streams.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["tpl", "a-sport"]);
        let result = out.lock().expect("lock").take().expect("result");
        assert_eq!(result.applied.add, 1);
        assert!(result.skipped.is_empty());
        // Everything outside `streams` is untouched.
        let (next, _) = draft.into_parts();
        assert_eq!(next.hooks, c.hooks);
        assert_eq!(next.provisioning, c.provisioning);
        assert_eq!(next.settings, c.settings);
        // Applying the rest leaves an empty proposal.
        let mut draft = Draft::canonical(next);
        mutation(
            "prov".to_owned(),
            Arc::clone(&answer),
            None,
            None,
            ApplyMode::Auto,
            None,
            Arc::default(),
        )(&mut draft)
        .expect("applied");
        let (next, _) = draft.into_parts();
        let def = discover(&next, "prov").expect("source");
        assert!(propose::propose(&next, def, &answer).is_empty());
    }

    #[test]
    fn a_prepared_proposal_is_used_only_for_its_own_config() {
        // Every copy of the template sends to the same UDP destination: each add conflicts.
        let outputs = json!([{ "type": "udp", "id": "out", "address": "239.1.1.1", "port": 1234 }]);
        let c = Arc::new(config(&outputs, 0, 20));
        let body = json!({ "complete": true, "channels": [
            { "key": "news", "inputs": [{ "type": "hls", "id": "m", "url": "https://o.example.net/n.m3u8" }] },
            { "key": "sport", "inputs": [{ "type": "hls", "id": "m", "url": "https://o.example.net/s.m3u8" }] }
        ] })
        .to_string();
        let (computed, _) = compute(&c, "prov", Some(body.as_bytes()), None);
        let answer = computed.answer.expect("answer");
        assert!(
            computed
                .proposal
                .items
                .iter()
                .all(|i| !i.problems.is_empty())
        );
        let prepared = Prepared {
            config: Arc::clone(&c),
            proposal: computed.proposal,
        };
        // The draft is the config the problems were found for: they are used as they are
        // (no validation in the lock) and the items with problems are skipped.
        let out: Arc<Mutex<Option<ProvisioningApplyResult>>> = Arc::default();
        let mut draft = Draft::canonical((*c).clone());
        mutation(
            "prov".to_owned(),
            Arc::clone(&answer),
            Some(prepared.clone()),
            None,
            ApplyMode::Manual,
            None,
            Arc::clone(&out),
        )(&mut draft)
        .expect("applied");
        assert_eq!(draft.streams.len(), 1);
        let result = out.lock().expect("lock").take().expect("result");
        assert_eq!(result.applied.add, 0);
        assert_eq!(result.skipped.len(), 2);
        // A draft that changed meanwhile is validated once; it does not validate, so the
        // change is refused as stale instead of applying unchecked items.
        let mut changed = (*c).clone();
        changed.streams[0].name = Some("changed".to_owned());
        let mut draft = Draft::canonical(changed);
        let error = mutation(
            "prov".to_owned(),
            Arc::clone(&answer),
            Some(prepared),
            None,
            ApplyMode::Manual,
            None,
            Arc::default(),
        )(&mut draft)
        .expect_err("stale");
        assert!(format!("{error:?}").contains(STALE), "{error:?}");
        assert_eq!(draft.streams.len(), 1);
    }

    #[tokio::test]
    async fn host_names_are_resolved_with_a_deadline() {
        let names: BTreeSet<String> = ["localhost".to_owned(), "nothing.invalid".to_owned()]
            .into_iter()
            .collect();
        let resolved = resolve_names(names).await;
        let local = resolved["localhost"].as_ref().expect("localhost resolves");
        assert!(local.iter().all(|ip| ip.is_loopback()), "{local:?}");
        assert_eq!(resolved["nothing.invalid"], None);
    }

    fn api_state(dir: &Path, text: &str) -> ApiState {
        use gammity_core::{
            RuntimeRegistry, SessionRegistry, SourceRegistry, Supervisor, SupervisorConfig,
            TaskTracker,
        };
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).expect("dir");
        let path = dir.join("gammity.json");
        std::fs::write(&path, text).expect("write");
        let store = gammity_config::ConfigStore::open(&path).expect("store");
        let sup = Supervisor::new(
            SourceRegistry::new(TaskTracker::new()),
            SupervisorConfig::default(),
        );
        let runtime = RuntimeRegistry::new(sup.view(), SessionRegistry::new());
        let (api, _commands) = ApiState::new(
            runtime,
            store,
            crate::LogBuffer::new(100),
            CancellationToken::new(),
        );
        api
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_automatic_apply_that_leaves_items_pending_is_not_repeated() {
        let dir = std::env::temp_dir().join(format!("gammity-prov-loop-{}", std::process::id()));
        let text = json!({
            "version": 1,
            "hooks": { "endpoints": [{ "type": "source_discover", "id": "channels",
                "url": "https://hook.example.net/d",
                "allowed_hosts": ["*.example.net", "o.example.net"] }] },
            "provisioning": { "sources": [{ "type": "discover", "id": "prov", "hook": "channels",
                "template": "tpl", "id_prefix": "a-", "apply": "auto", "refresh_s": 0 }] },
            "streams": [{ "id": "tpl", "enabled": false, "inputs": [] }]
        })
        .to_string();
        let api = api_state(&dir, &text);
        let body = json!({ "complete": true, "channels": [
            { "key": "news", "name": "Example News",
              "inputs": [{ "type": "hls", "id": "m", "url": "https://o.example.net/n.m3u8" }] }
        ] })
        .to_string();
        let registry = Arc::clone(api.provisioning());
        let source = Arc::new(Source {
            id: "prov".to_owned(),
            fetch: tokio::sync::Mutex::new(()),
            compute: tokio::sync::Mutex::new(()),
            state: Mutex::new(State {
                stored: Some(Stored {
                    raw: Arc::new(body.into_bytes()),
                    parsed: None,
                }),
                generation: 1,
                ..State::default()
            }),
            cancel: CancellationToken::new(),
        });
        registry
            .lock()
            .insert("prov".to_owned(), Arc::clone(&source));
        // A scrape only reads what is cached: nothing was computed yet.
        let def = api.config().config().provisioning.sources[0].clone();
        assert_eq!(registry.cached_status(&api, &def).pending.add, 0);
        assert!(source.state().computed.is_none());
        // Every apply renames the new stream afterwards: applying never empties the proposal.
        *registry.tamper.lock().expect("lock") = Some(("news".to_owned(), 0));

        // Run 1: applied, one item left pending, the loop guard stops.
        let before = api.config().revision().as_str().to_owned();
        registry.auto_apply(&api, &source, &def).await;
        let first = api.config().revision().as_str().to_owned();
        assert_ne!(first, before, "the first automatic apply writes");
        assert_eq!(
            api.config()
                .config()
                .stream("a-news")
                .and_then(|s| s.name.clone()),
            Some("tampered 1".to_owned())
        );
        let stopped = source.state().stopped;
        assert!(stopped.is_some());
        let status = registry.status(&api, &def).await;
        assert!(
            status
                .held
                .as_deref()
                .unwrap_or("")
                .contains("left 1 item(s) pending"),
            "{:?}",
            status.held
        );
        assert_eq!(status.pending.update, 1);

        // Run 2, same answer, same proposal: nothing is applied again.
        registry.auto_apply(&api, &source, &def).await;
        assert_eq!(api.config().revision().as_str(), first);
        assert_eq!(source.state().stopped, stopped);
        assert!(registry.status(&api, &def).await.held.is_some());

        // A manual apply clears the guard.
        let response = apply_change(&api, "prov", None, first.clone(), ApplyMode::Manual).await;
        assert!(response.status().is_success(), "{}", response.status());
        assert_ne!(api.config().revision().as_str(), first);
        assert!(source.state().stopped.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stray_answers_are_removed() {
        let dir = std::env::temp_dir().join(format!("gammity-prov-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        save(&dir.join("keep.json"), b"{}").expect("save");
        save(&dir.join("gone.json"), b"{}").expect("save");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("keep.json"))
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        remove_strays(&dir, &["keep".to_owned()]);
        assert!(dir.join("keep.json").exists());
        assert!(!dir.join("gone.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn problem_paths_name_their_stream() {
        assert_eq!(
            stream_index("streams[3].outputs[0].port"),
            Some((3, "outputs[0].port"))
        );
        assert_eq!(stream_index("streams[12]"), Some((12, "")));
        assert_eq!(stream_index("hooks.endpoints[0]"), None);
        assert_eq!(text_of("", "is wrong"), "is wrong");
        assert_eq!(text_of("inputs", "is wrong"), "inputs: is wrong");
    }
}
