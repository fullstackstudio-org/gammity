//! The driver of the controller election (task 15.2): runs the pure state machine of
//! [`super::election`] on this node.
//!
//! - Every [`TICK`] it feeds the machine the time of the election clock ([`super::clock`]:
//!   `CLOCK_BOOTTIME` on Linux, so it keeps running through a suspend) and the hints of the
//!   heartbeat view (whether a majority of candidates answers, whether an answering node names
//!   a controller whose lease it reported still runs), narrows the quarantine of a node that
//!   started without a usable term file with the `lease_ms` the other candidates publish,
//!   persists what the machine asks to persist, and sends its asks and releases
//!   over the signed peer transport: `POST /cluster/v1/election/request`, `.../renew` and
//!   `.../release`, each answer signed by the voter and bound to the request.
//! - The routes hand incoming asks to the machine and persist a grant
//!   (`<data_dir>/cluster/term.json`, synced) *before* the answer leaves. The machine is
//!   behind one async mutex that is held across that write, so a grant and the record of it
//!   can never be reordered with another message. The machine is copied before an ask; when
//!   the write fails the copy is put back, so a grant that is not on disk leaves no trace.
//! - One process owns the term file: it holds `term.lock` next to it (see [`TermFile::lock`]).
//! - It publishes what this node knows: whether it is controller and until when (a time of
//!   the election clock, so the check is exact between ticks), whom it follows, the highest
//!   controller term it has seen (the [`TermFence`] that refuses orders of a stale
//!   controller), the `cluster_controller_changed` event and the log line of every change.
//!
//! Without the `controller` role a node takes no part: it learns the controller from the
//! status documents of the others (a node that claims to be controller, highest term first).

use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use gammity_config::model::{Cluster, ClusterRole, MAX_CLUSTER_NODES};
use gammity_core::{StreamEvent, StreamEventKind, StreamId};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, MutexGuard};
use tokio_util::sync::CancellationToken;

use super::clock;
use super::election::{
    self, Answer, Ask, AskKind, Effect, Election, Hints, PeerHint, Refusal, Release, RoleKind,
    Settings,
};
use super::term::{StaleTerm, TermFence, TermFile, TermRecord};
use super::view::ClusterView;
use super::{ClusterService, PREFIX};
use crate::ApiState;
use crate::dto::{ControllerInfo, ControllerView, ElectionRole, NodeState};
use crate::peer::auth::now_ms;

/// Interval of the election timer.
pub const TICK: Duration = Duration::from_millis(100);

/// The body of an ask (`request` and `renew`); the candidate is the verified sender.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskBody {
    /// The term asked for.
    pub term: u64,
    /// The candidate's round, echoed in the answer.
    pub round: u64,
    /// The candidate's lease length.
    pub lease_ms: u64,
    /// The candidate's list of candidates, sorted.
    pub candidates: Vec<String>,
}

/// The answer to an ask.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerBody {
    /// Whether the term was granted.
    pub granted: bool,
    /// The term granted, or the voter's recorded term.
    pub term: u64,
    /// The round of the ask.
    pub round: u64,
    /// The holder of the voter's lease, when refused for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<String>,
    /// Why it was refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// The body of a release; the candidate is the verified sender.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseBody {
    /// The term given back.
    pub term: u64,
}

impl From<&Answer> for AnswerBody {
    fn from(a: &Answer) -> Self {
        Self {
            granted: a.granted,
            term: a.term,
            round: a.round,
            holder: a.holder.clone(),
            reason: a.reason.map(|r| r.as_str().to_owned()),
        }
    }
}

impl From<AnswerBody> for Answer {
    fn from(b: AnswerBody) -> Self {
        Self {
            granted: b.granted,
            term: b.term,
            round: b.round,
            holder: b.holder,
            reason: b.reason.as_deref().and_then(Refusal::parse),
        }
    }
}

/// The election settings of a cluster section.
#[must_use]
pub fn settings_of(cluster: &Cluster) -> Settings {
    Settings::new(
        &cluster.id,
        cluster
            .nodes
            .iter()
            .filter(|n| n.roles.contains(&ClusterRole::Controller))
            .map(|n| n.id.clone()),
        u64::from(cluster.lease_ms),
    )
}

/// The controller as this node knows it; times on the election clock of [`Controller::now`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Belief {
    id: Option<String>,
    term: u64,
    until: Option<u64>,
    is_self: bool,
    since: Option<u64>,
}

/// What the driver publishes for the status, the API and the metrics.
#[derive(Debug, Clone)]
struct Published {
    belief: Belief,
    role: ElectionRole,
    settings: Settings,
    record: TermRecord,
    /// The end of the quarantine (election clock), while it runs.
    quarantine_until: Option<u64>,
    /// The controller id last reported as an event, and since when there has been none.
    reported: Option<String>,
    none_since: Option<u64>,
}

/// This node's own term while it is controller: term, end of validity, since when (election
/// clock). Set while the machine is locked, before any release of that machine leaves, so it
/// is never later than the machine itself.
type Live = Option<(u64, u64, u64)>;

#[derive(Debug)]
struct Inner {
    machine: Mutex<Option<Election>>,
    live: RwLock<Live>,
    file: TermFile,
    /// The election clock at the start; [`Controller::now`] counts from it.
    base: u64,
    fence: TermFence,
    published: RwLock<Published>,
    error: Option<String>,
    /// The exclusive lock of the term file, held for the life of the process.
    _lock: Option<std::fs::File>,
}

/// The election of this node. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Controller {
    inner: Arc<Inner>,
}

fn seed() -> u64 {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        // Only the back-off depends on it.
        return now_ms() ^ u64::from(std::process::id());
    }
    u64::from_le_bytes(bytes)
}

impl Controller {
    /// The election of `cluster` with the term file under `data_dir`. A term file that
    /// cannot be read, or that another process holds locked, disables the election on this
    /// node (it could otherwise grant a term twice); the reason is logged and shown.
    #[must_use]
    pub fn new(cluster: &Cluster, data_dir: &std::path::Path) -> Self {
        let file = TermFile::in_data_dir(data_dir);
        let settings = settings_of(cluster);
        let base = clock::now_ms();
        let (lock, loaded) = match file.lock() {
            Ok(lock) => (Some(lock), file.load()),
            Err(e) => (None, Err(e)),
        };
        let (machine, record, error) = match loaded {
            Ok(record) => {
                let machine = Election::new(settings.clone(), record.clone(), 0, seed());
                if settings.is_candidate() && machine.quarantine_until(0).is_some() {
                    tracing::warn!(
                        path = %file.path().display(),
                        "the election term file is missing or names no candidate (a first start, a lost data directory or a repaired file); this node neither grants nor stands until 1.1 x the longest lease_ms of the other candidates has passed"
                    );
                }
                (Some(machine), record, None)
            }
            Err(e) => {
                let message = format!(
                    "cannot use the election term file {}: {e}; this node takes no part in the controller election until this is fixed",
                    file.path().display()
                );
                tracing::error!("{message}");
                (None, TermRecord::default(), Some(message))
            }
        };
        let fence = TermFence::default();
        let role = if error.is_some() {
            ElectionRole::Disabled
        } else if settings.is_candidate() {
            ElectionRole::Follower
        } else {
            ElectionRole::Observer
        };
        Self {
            inner: Arc::new(Inner {
                machine: Mutex::new(machine),
                live: RwLock::new(None),
                file,
                base,
                fence,
                published: RwLock::new(Published {
                    belief: Belief::default(),
                    role,
                    settings,
                    record,
                    quarantine_until: None,
                    reported: None,
                    none_since: Some(0),
                }),
                error,
                _lock: lock,
            }),
        }
    }

    /// Milliseconds of the election clock since this controller was made.
    fn now(&self) -> u64 {
        clock::now_ms().saturating_sub(self.inner.base)
    }

    /// Records whether the machine makes this node controller now; called with the machine
    /// locked after every change of it.
    fn sync_live(&self, machine: Option<&Election>, now: u64) {
        let live = machine.and_then(|m| {
            let (term, until) = m.controller_until(now)?;
            let since = m.snapshot(now).controller_since.unwrap_or(now);
            Some((term, until, since))
        });
        *self
            .inner
            .live
            .write()
            .unwrap_or_else(PoisonError::into_inner) = live;
    }

    /// What was published, with this node's own controllership taken from the live state
    /// (exact between ticks).
    fn published(&self) -> Published {
        let mut p = self
            .inner
            .published
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let live = *self
            .inner
            .live
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        match live {
            Some((term, until, since)) if self.now() < until => {
                p.belief = Belief {
                    id: Some(p.settings.id.clone()),
                    term,
                    until: Some(until),
                    is_self: true,
                    since: Some(since),
                };
            }
            _ if p.belief.is_self => p.belief = Belief::default(),
            _ => {}
        }
        p
    }

    /// The term in which this node is controller right now, if it is.
    #[must_use]
    pub fn controller_term(&self) -> Option<u64> {
        let p = self.published();
        let now = self.now();
        (p.belief.is_self && p.belief.until.is_some_and(|u| now < u)).then_some(p.belief.term)
    }

    /// The highest term this node knows from the election: the highest controller term seen,
    /// or the term it granted last (to itself or another candidate), whichever is higher. A
    /// controller only writes shared config in a term it won, so its voters know that term.
    pub async fn known_term(&self) -> u64 {
        let granted = self
            .inner
            .machine
            .lock()
            .await
            .as_ref()
            .map_or(0, |m| m.record().term);
        self.inner.fence.highest().max(granted)
    }

    /// Makes this node believe `id` is controller in `term` (tests of routes that only the
    /// controller may call).
    #[cfg(test)]
    pub(crate) fn believe(&self, id: &str, term: u64) {
        self.inner
            .published
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .belief = Belief {
            id: Some(id.to_owned()),
            term,
            until: None,
            is_self: false,
            since: None,
        };
        self.inner.fence.observe(term);
    }

    /// The highest controller term seen.
    #[must_use]
    pub fn highest_term(&self) -> u64 {
        self.inner.fence.highest()
    }

    /// Checks the term of a controller order (AD-44): refused when lower than the highest
    /// term seen, else accepted and recorded.
    pub fn check_term(&self, term: u64) -> Result<(), StaleTerm> {
        self.inner.fence.check(term)
    }

    /// The controller part of this node's status document.
    #[must_use]
    pub fn info(&self) -> ControllerInfo {
        let p = self.published();
        let now = self.now();
        let live = p.belief.until.is_none_or(|u| now < u);
        ControllerInfo {
            term: self.inner.fence.highest(),
            id: p.belief.id.clone().filter(|_| live),
            lease_remaining_ms: p
                .belief
                .until
                .filter(|_| live)
                .map(|u| u.saturating_sub(now)),
            lease_ms: Some(p.settings.lease_ms),
        }
    }

    /// `GET /api/v1/cluster/controller`.
    #[must_use]
    pub fn view(&self) -> ControllerView {
        let p = self.published();
        let now = self.now();
        let wall = now_ms();
        let live = p.belief.until.is_none_or(|u| now < u);
        let remaining = p
            .belief
            .until
            .filter(|_| live)
            .map(|u| u.saturating_sub(now));
        let is_self = p.belief.is_self && live && p.belief.id.is_some();
        ControllerView {
            id: p.belief.id.clone().filter(|_| live),
            is_self,
            term: self.inner.fence.highest(),
            role: if is_self {
                ElectionRole::Controller
            } else if p.role == ElectionRole::Controller {
                ElectionRole::Follower
            } else {
                p.role
            },
            lease_remaining_ms: remaining,
            lease_expires_ms: remaining.map(|r| wall.saturating_add(r)),
            since_ms: p
                .belief
                .since
                .filter(|_| is_self)
                .map(|s| wall.saturating_sub(now.saturating_sub(s))),
            candidates: p.settings.candidates.clone(),
            majority: u32::try_from(election::majority(p.settings.candidates.len()))
                .unwrap_or(u32::MAX),
            lease_ms: u32::try_from(p.settings.lease_ms).unwrap_or(u32::MAX),
            voted_term: p.record.term,
            voted_for: p.record.granted_to,
            quarantine_remaining_ms: p.quarantine_until.filter(|&u| now < u).map(|u| u - now),
            error: self.inner.error.clone(),
        }
    }

    /// Persists the `Persist` effects in order while the machine is locked and returns the
    /// rest; a failed write aborts the round and drops what depends on it.
    async fn settle(
        &self,
        machine: &mut MutexGuard<'_, Option<Election>>,
        now: u64,
        effects: Vec<Effect>,
    ) -> Vec<Effect> {
        let mut out = Vec::new();
        for effect in effects {
            match effect {
                Effect::Persist(record) => match self.persist(record.clone()).await {
                    Ok(()) => {
                        if let Some(m) = machine.as_mut() {
                            m.persisted(&record);
                        }
                    }
                    Err(e) => {
                        tracing::error!(
                            path = %self.inner.file.path().display(),
                            "cannot write the election term file, not standing: {e}"
                        );
                        if let Some(m) = machine.as_mut() {
                            m.abort(now);
                        }
                        out.retain(|e| matches!(e, Effect::Release { .. }));
                        return out;
                    }
                },
                other => out.push(other),
            }
        }
        out
    }

    async fn persist(&self, record: TermRecord) -> std::io::Result<()> {
        let file = self.inner.file.clone();
        tokio::task::spawn_blocking(move || file.store(&record))
            .await
            .map_err(std::io::Error::other)?
    }

    /// Handles an ask of `sender` that came by the route `kind`.
    pub async fn on_ask(&self, kind: AskKind, sender: &str, body: AskBody) -> AnswerBody {
        let mut machine = self.inner.machine.lock().await;
        let now = self.now();
        let Some(m) = machine.as_mut() else {
            return (&Answer::refused(0, body.round, Refusal::Storage, None)).into();
        };
        if body.candidates.len() > MAX_CLUSTER_NODES {
            return (&Answer::refused(
                m.record().term,
                body.round,
                Refusal::CandidatesDiffer,
                None,
            ))
                .into();
        }
        let ask = Ask {
            kind,
            candidate: sender.to_owned(),
            term: body.term,
            round: body.round,
            lease_ms: body.lease_ms,
            candidates: body.candidates,
        };
        // The state before the ask: put back when the grant cannot be written, so nothing of
        // it (the record, the lease, a longer lease) lives on in memory only.
        let before = m.clone();
        let (answer, persist) = m.on_ask(now, &ask);
        if let Some(record) = persist {
            match self.persist(record.clone()).await {
                Ok(()) => m.persisted(&record),
                Err(e) => {
                    tracing::error!(
                        path = %self.inner.file.path().display(),
                        "cannot write the election term file, refusing the grant: {e}"
                    );
                    *m = before;
                    let voted = m.record().term;
                    self.sync_live(Some(m), now);
                    return (&Answer::refused(voted, ask.round, Refusal::Storage, None)).into();
                }
            }
        }
        self.sync_live(Some(m), now);
        if answer.granted && kind == AskKind::Renew {
            // Only an established controller renews.
            self.inner.fence.observe(ask.term);
        }
        (&answer).into()
    }

    /// Handles a release of `sender`.
    pub async fn on_release(&self, sender: &str, body: &ReleaseBody) {
        let mut machine = self.inner.machine.lock().await;
        if let Some(m) = machine.as_mut() {
            m.on_release(&Release {
                candidate: sender.to_owned(),
                term: body.term,
            });
        }
    }

    /// Runs the timer until `cancel`.
    pub async fn run(&self, service: ClusterService, api: ApiState, cancel: CancellationToken) {
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            self.step(&service, &api).await;
        }
    }

    /// One tick: reconfigure, tick the machine, send, publish.
    pub async fn step(&self, service: &ClusterService, api: &ApiState) {
        let cluster = service.current();
        let settings = settings_of(&cluster);
        let view = service.view();
        let hints = hints(&settings, &view);
        let bound = election::quarantine_bound(&settings, |id| {
            view.peer(id)?.status.as_ref()?.controller.lease_ms
        });
        let fence = self.inner.fence.highest();
        let sends = {
            let mut machine = self.inner.machine.lock().await;
            let now = self.now();
            let effects = match machine.as_mut() {
                Some(m) => {
                    let mut fx = m.reconfigure(now, settings.clone());
                    m.narrow_quarantine(bound);
                    m.observe_term(fence);
                    fx.extend(m.tick(now, hints));
                    fx
                }
                None => Vec::new(),
            };
            let sends = self.settle(&mut machine, now, effects).await;
            self.sync_live(machine.as_ref(), now);
            sends
        };
        self.dispatch(service, sends);
        self.publish(&settings, &view, api).await;
    }

    /// Sends asks and releases, each on its own task; answers go back to the machine.
    fn dispatch(&self, service: &ClusterService, effects: Vec<Effect>) {
        let cluster = service.current();
        let timeout =
            Duration::from_millis(election::renew_interval(u64::from(cluster.lease_ms)) * 9 / 10)
                .max(Duration::from_millis(100));
        for effect in effects {
            match effect {
                Effect::Ask { to, ask } => {
                    let Some(url) = cluster.node(&to).map(|n| n.url.clone()) else {
                        continue;
                    };
                    let this = self.clone();
                    let service = service.clone();
                    tokio::spawn(async move {
                        let route = match ask.kind {
                            AskKind::Request => "request",
                            AskKind::Renew => "renew",
                        };
                        let path = format!("{PREFIX}/election/{route}");
                        let body = AskBody {
                            term: ask.term,
                            round: ask.round,
                            lease_ms: ask.lease_ms,
                            candidates: ask.candidates.clone(),
                        };
                        let call = service.call(&to, &url, &path, 4096, timeout);
                        let result = service
                            .client()
                            .post_json::<AskBody, AnswerBody>(&call, &body)
                            .await;
                        match result {
                            Ok((answer, _)) => this.on_answer(&service, &to, answer.into()).await,
                            Err(e) => {
                                tracing::debug!(node = %to, route, "election ask failed: {e:?}");
                            }
                        }
                    });
                }
                Effect::Release { to, release } => {
                    let Some(url) = cluster.node(&to).map(|n| n.url.clone()) else {
                        continue;
                    };
                    let service = service.clone();
                    tokio::spawn(async move {
                        let path = format!("{PREFIX}/election/release");
                        let call = service.call(&to, &url, &path, 4096, timeout);
                        let body = ReleaseBody { term: release.term };
                        if let Err(e) = service
                            .client()
                            .post_json::<ReleaseBody, serde_json::Value>(&call, &body)
                            .await
                        {
                            tracing::debug!(node = %to, "election release failed: {e:?}");
                        }
                    });
                }
                Effect::Persist(_) => {}
            }
        }
    }

    async fn on_answer(&self, service: &ClusterService, from: &str, answer: Answer) {
        let sends = {
            let mut machine = self.inner.machine.lock().await;
            let now = self.now();
            let effects = match machine.as_mut() {
                Some(m) => m.on_answer(now, from, &answer),
                None => Vec::new(),
            };
            let sends = self.settle(&mut machine, now, effects).await;
            self.sync_live(machine.as_ref(), now);
            sends
        };
        self.dispatch(service, sends);
    }

    /// Publishes what this node knows and reports changes.
    async fn publish(&self, settings: &Settings, view: &ClusterView, api: &ApiState) {
        let (snapshot, record, quarantine_until) = {
            let machine = self.inner.machine.lock().await;
            let now = self.now();
            match machine.as_ref() {
                Some(m) => (
                    Some(m.snapshot(now)),
                    m.record().clone(),
                    m.quarantine_until(now),
                ),
                None => (None, TermRecord::default(), None),
            }
        };
        let first_hand = snapshot.as_ref().and_then(|s| {
            s.controller.as_ref().map(|(id, term, until)| Belief {
                id: Some(id.clone()),
                term: *term,
                until: Some(*until),
                is_self: *id == settings.id,
                since: s.controller_since,
            })
        });
        let claimed = claimed_controller(view, self.inner.fence.highest(), self.now());
        let belief = first_hand.or(claimed).unwrap_or_default();
        if belief.id.is_some() {
            self.inner.fence.observe(belief.term);
        }
        let role = match (&self.inner.error, snapshot.as_ref().map(|s| s.role)) {
            (Some(_), _) | (None, None) => ElectionRole::Disabled,
            (None, Some(RoleKind::Observer)) => ElectionRole::Observer,
            (None, Some(RoleKind::Follower)) => ElectionRole::Follower,
            (None, Some(RoleKind::Candidate)) => ElectionRole::Candidate,
            (None, Some(RoleKind::Controller)) => ElectionRole::Controller,
        };
        let event = {
            let mut p = self
                .inner
                .published
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let now = self.now();
            let changed_term = belief.id.is_some() && belief.term != p.belief.term;
            p.belief = belief.clone();
            p.role = role;
            p.settings = settings.clone();
            p.record = record;
            p.quarantine_until = quarantine_until;
            match &belief.id {
                Some(id) => {
                    p.none_since = None;
                    if p.reported.as_deref() != Some(id.as_str()) || changed_term {
                        let from = p.reported.replace(id.clone());
                        Some((Some(id.clone()), from))
                    } else {
                        None
                    }
                }
                None => {
                    let since = *p.none_since.get_or_insert(now);
                    // A handover passes through "none" for a moment; only a lasting gap of a
                    // lease is reported.
                    let lasting = now.saturating_sub(since) >= settings.lease_ms;
                    if lasting && p.reported.is_some() {
                        Some((None, p.reported.take()))
                    } else {
                        None
                    }
                }
            }
        };
        if let Some((to, from)) = event {
            report(api, settings, &belief, to, from);
        }
    }
}

/// The hints of the heartbeat for the machine.
fn hints(settings: &Settings, view: &ClusterView) -> Hints {
    hints_at(settings, view, Instant::now())
}

/// The hints at `now`: a peer answers when its last poll did; the controller it names counts
/// while the lease it reported runs from that poll (a dead controller stops counting when
/// its own validity ends, not when its peers mark it down seconds later).
fn hints_at(settings: &Settings, view: &ClusterView, now: Instant) -> Hints {
    Hints::from_peers(
        settings,
        view.peers().map(|(id, p)| {
            let answering = matches!(p.state, NodeState::Up | NodeState::Draining) && p.missed == 0;
            let names = p.status.as_ref().and_then(|s| {
                let valid = match (s.controller.lease_remaining_ms, p.last_ok) {
                    (Some(r), Some(at)) => now < at + Duration::from_millis(r),
                    _ => false,
                };
                s.controller.id.as_deref().filter(|_| valid)
            });
            PeerHint {
                id: id.as_str(),
                answering,
                names,
            }
        }),
    )
}

/// The controller as the heartbeat shows it: a node that answers and claims to be controller
/// itself, with a term not below `fence`; the highest term wins. `now` is the election clock,
/// the end of its lease is converted to it.
fn claimed_controller(view: &ClusterView, fence: u64, now: u64) -> Option<Belief> {
    let instant = Instant::now();
    view.peers()
        .filter(|(_, p)| p.state == NodeState::Up)
        .filter_map(|(id, p)| {
            let s = p.status.as_ref()?;
            (s.controller.id.as_deref() == Some(id.as_str()) && s.controller.term >= fence).then(
                || {
                    (
                        s.controller.term,
                        id.clone(),
                        s.controller.lease_remaining_ms,
                        p.last_ok,
                    )
                },
            )
        })
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)))
        .map(|(term, id, remaining, seen)| Belief {
            id: Some(id),
            term,
            until: match (remaining, seen) {
                (Some(r), Some(at)) => Some(
                    now.saturating_add(
                        u64::try_from(
                            (at + Duration::from_millis(r))
                                .saturating_duration_since(instant)
                                .as_millis(),
                        )
                        .unwrap_or(u64::MAX),
                    ),
                ),
                _ => None,
            },
            is_self: false,
            since: None,
        })
}

/// Logs a change of the controller and publishes `cluster_controller_changed`.
fn report(
    api: &ApiState,
    settings: &Settings,
    belief: &Belief,
    to: Option<String>,
    from: Option<String>,
) {
    let reason = match &to {
        Some(id) if *id == settings.id => {
            format!("this node is controller in term {}", belief.term)
        }
        Some(id) => format!("{id} is controller in term {}", belief.term),
        None => "no controller".to_owned(),
    };
    match &to {
        Some(id) => tracing::info!(
            controller = %id,
            term = belief.term,
            previous = from.as_deref().unwrap_or("none"),
            "cluster controller changed"
        ),
        None => tracing::warn!(
            previous = from.as_deref().unwrap_or("none"),
            "the cluster has no controller"
        ),
    }
    api.runtime().events().send(StreamEvent {
        stream: StreamId::new(""),
        kind: StreamEventKind::ClusterControllerChanged,
        input: to,
        from,
        reason,
        at_ms: now_ms(),
        switch: None,
    });
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::dto::NodeStatus;

    fn cluster(id: &str) -> Cluster {
        let node = |n: &str| serde_json::json!({ "id": n, "url": "http://127.0.0.1:9", "roles": ["controller"] });
        serde_json::from_value(serde_json::json!({
            "id": id,
            "secret": "test-secret-0123456789abcdef-0123",
            "allow_plaintext": true,
            "nodes": [node("n0"), node("n1"), node("n2")],
        }))
        .unwrap()
    }

    fn data_dir(tag: &str) -> std::path::PathBuf {
        let d =
            std::env::temp_dir().join(format!("gammity-controller-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn ask(term: u64) -> AskBody {
        AskBody {
            term,
            round: 1,
            lease_ms: 3000,
            candidates: vec!["n0".into(), "n1".into(), "n2".into()],
        }
    }

    /// Makes every write of the term file fail: its temporary file is a directory.
    fn break_disk(dir: &std::path::Path) -> std::path::PathBuf {
        let blocker = dir
            .join("cluster")
            .join(format!("term.json.{}.tmp", std::process::id()));
        std::fs::create_dir_all(&blocker).unwrap();
        blocker
    }

    fn on_disk(dir: &std::path::Path) -> TermRecord {
        TermFile::in_data_dir(dir).load().unwrap()
    }

    #[tokio::test]
    async fn a_grant_that_cannot_be_written_is_rolled_back() {
        let dir = data_dir("rollback");
        let stood = TermRecord {
            term: 1,
            granted_to: Some("n0".into()),
            lease_ms: 3000,
        };
        TermFile::in_data_dir(&dir).store(&stood).unwrap();
        let c = Controller::new(&cluster("n0"), &dir);
        let blocker = break_disk(&dir);
        let a = c.on_ask(AskKind::Request, "n1", ask(2)).await;
        assert!(!a.granted);
        assert_eq!(a.reason.as_deref(), Some("storage"));
        assert_eq!(a.term, 1);
        {
            let m = c.inner.machine.lock().await;
            let m = m.as_ref().unwrap();
            assert_eq!(m.record(), &stood, "the unwritten grant stayed in memory");
            assert!(m.snapshot(c.now()).controller.is_none());
        }
        // Before the fix the voter kept (2, n1) and granted n1's renewals from memory only;
        // now a renewal needs the disk as well.
        let a = c.on_ask(AskKind::Renew, "n1", ask(2)).await;
        assert_eq!(a.reason.as_deref(), Some("storage"), "{a:?}");
        assert_eq!(on_disk(&dir), stood);
        std::fs::remove_dir(&blocker).unwrap();
        let a = c.on_ask(AskKind::Renew, "n1", ask(2)).await;
        assert!(a.granted, "{a:?}");
        let written = on_disk(&dir);
        assert_eq!(
            (written.term, written.granted_to.as_deref()),
            (2, Some("n1"))
        );
        // A longer lease of the same term is written before it is granted, too.
        break_disk(&dir);
        let mut long = ask(2);
        long.lease_ms = 9000;
        let a = c.on_ask(AskKind::Renew, "n1", long.clone()).await;
        assert_eq!(a.reason.as_deref(), Some("storage"), "{a:?}");
        std::fs::remove_dir(&blocker).unwrap();
        assert!(c.on_ask(AskKind::Renew, "n1", long).await.granted);
        assert_eq!(on_disk(&dir).lease_ms, 9000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_node_without_a_term_file_is_in_quarantine() {
        let dir = data_dir("quarantine");
        let c = Controller::new(&cluster("n0"), &dir);
        let a = c.on_ask(AskKind::Request, "n1", ask(5)).await;
        assert_eq!(a.reason.as_deref(), Some("quarantine"), "{a:?}");
        {
            let m = c.inner.machine.lock().await;
            let until = m.as_ref().unwrap().quarantine_until(c.now()).unwrap();
            // Nothing heard from the others yet: the longest lease of all counts.
            assert!(until >= 60_000, "{until}");
        }
        assert!(!TermFile::in_data_dir(&dir).path().exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_process_on_the_same_data_dir_is_disabled() {
        let dir = data_dir("lock");
        let first = Controller::new(&cluster("n0"), &dir);
        assert!(first.view().error.is_none());
        let second = Controller::new(&cluster("n0"), &dir);
        let view = second.view();
        assert_eq!(view.role, ElectionRole::Disabled);
        assert!(
            view.error.as_deref().unwrap().contains("another process"),
            "{view:?}"
        );
        drop(second);
        drop(first);
        let third = Controller::new(&cluster("n0"), &dir);
        assert!(third.view().error.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn status(controller: Option<&str>, remaining: Option<u64>) -> NodeStatus {
        NodeStatus {
            protocol: super::super::view::PROTOCOL.to_owned(),
            controller: ControllerInfo {
                term: 3,
                id: controller.map(str::to_owned),
                lease_remaining_ms: remaining,
                lease_ms: Some(1000),
            },
            ..NodeStatus::default()
        }
    }

    #[test]
    fn a_dead_controller_stops_blocking_when_its_lease_ends() {
        // Before the fix any self-claim of a peer still `up` blocked standing; the harness
        // marks a node down only after dead_after_ms, so a dead controller blocked the
        // election for ~3 s past its death.
        let s = settings_of(&cluster("n0"));
        let t0 = Instant::now();
        let mut view = ClusterView::new();
        view.set_peers(["n1", "n2"], t0);
        view.record_ok("n1", status(Some("n1"), Some(900)), Duration::ZERO, 0, t0);
        view.record_ok("n2", status(Some("n1"), Some(1000)), Duration::ZERO, 0, t0);
        let h = hints_at(&s, &view, t0 + Duration::from_millis(500));
        assert!(h.majority_reachable && h.controller_seen);
        // n1 dies: its last claim ran until t0 + 900 ms, n2's first-hand lease until 1000 ms.
        let h = hints_at(&s, &view, t0 + Duration::from_millis(950));
        assert!(h.controller_seen, "n2 still holds n1's lease");
        let h = hints_at(&s, &view, t0 + Duration::from_millis(1000));
        assert!(!h.controller_seen, "{h:?}");
        // A missed poll ends a peer's say at once.
        view.record_failure(
            "n2",
            super::super::view::PollFailure::Unreachable("refused".into()),
            Duration::from_secs(4),
            t0 + Duration::from_millis(100),
        );
        let h = hints_at(&s, &view, t0 + Duration::from_millis(200));
        assert!(h.controller_seen, "n1 itself still answers");
        assert!(h.majority_reachable);
    }

    #[test]
    fn answers_survive_the_wire() {
        let a = Answer::refused(4, 9, Refusal::Leased, Some("n2".into()));
        let body: AnswerBody = (&a).into();
        let text = serde_json::to_string(&body).unwrap();
        assert_eq!(
            text,
            r#"{"granted":false,"term":4,"round":9,"holder":"n2","reason":"leased"}"#
        );
        let back: Answer = serde_json::from_str::<AnswerBody>(&text).unwrap().into();
        assert_eq!(back, a);
        // An unknown reason of a newer version is still a refusal.
        let newer: Answer = serde_json::from_str::<AnswerBody>(
            r#"{"granted":false,"term":4,"round":9,"reason":"something_new"}"#,
        )
        .unwrap()
        .into();
        assert!(!newer.granted && newer.reason.is_none());
        assert!(
            serde_json::from_str::<AskBody>(
                r#"{"term":1,"round":1,"lease_ms":1,"candidates":[],"x":1}"#
            )
            .is_err()
        );
    }
}
