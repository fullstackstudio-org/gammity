//! Cluster alignment, the cluster part: the decider on the controller and the exchange with
//! the members (see `.claude/plans/cluster-align.md` and `docs/alignment.md`).
//!
//! - [`clockfit`]: the offset of every member's cluster clock, fitted from the exchanges.
//! - [`exchange`]: the signed route `POST /cluster/v1/align/exchange`, its wire format, the
//!   member side and the conversions between the clocks.
//! - [`plan`]: the decider's data in the decider's clock.
//! - [`decider`]: the pure decider: from the members' facts to plans.
//! - [`runtime`]: the task of the controller that runs the decider over the live view of the
//!   cluster, and what every member does without one (hold the delay after ten minutes).
//! - [`store`]: the file `<data_dir>/align/plans.json`.
//! - [`events`]: `align_lost`, `align_restored` and `align_retarget`.
//! - [`view`]: the API views (`GET /api/v1/cluster/align`, the `align` block of a stream and
//!   `GET /api/v1/streams/{id}/align`) and the retarget requests.
//!
//! [`Align`] is the state of this node: the streams it aligns (given by the wiring through
//! [`AlignStreams`]), what it last heard from a decider, and, on the decider, one link per
//! member (its clock fit, whether an exchange is in flight, whether it knows the route).

pub mod clockfit;
pub mod decider;
pub mod events;
pub mod exchange;
pub mod plan;
pub mod runtime;
pub mod store;
pub mod view;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use gammity_core::align::{AlignStatus, Schedule};
use tokio::time::Instant;

use clockfit::{ClockFit, Estimate};
use exchange::{
    ExchangeAnswer, ExchangeError, ExchangeRequest, Exchanged, MAX_PAGES, Now, PAGE_TIMEOUT,
    UNSUPPORTED_RETRY, WirePlan, member_facts, pages, schedule_of, wire_facts, wire_plan,
};
use plan::{MemberFacts, Plan, Policy};

use super::{ClusterService, PREFIX, clock};

/// One aligned stream of this node, as the wiring sees it.
#[derive(Debug, Clone)]
pub struct LocalStream {
    /// The align key (`align.key`, else the stream id).
    pub key: String,
    /// The stream id.
    pub stream: String,
    /// What its buffer reports.
    pub status: Arc<AlignStatus>,
    /// The schedule it applies.
    pub schedule: Option<Schedule>,
    /// Its policy (`retarget`, `raise_after_s`, `tolerance_ms`).
    pub policy: Policy,
}

/// The aligned streams of this node (implemented by the wiring over the stream registry).
pub trait AlignStreams: Send + Sync + std::fmt::Debug {
    /// Every aligned stream running here.
    fn streams(&self) -> Vec<LocalStream>;
    /// Hands a schedule (or none) to the streams with align key `key`.
    fn apply(&self, key: &str, schedule: Option<Schedule>);
}

/// A plan as a member received it: its wire form and the schedule made of it.
#[derive(Debug, Clone)]
pub struct MemberPlan {
    /// As it came.
    pub wire: WirePlan,
    /// The schedule (moments as `Instant`s).
    pub schedule: Option<Schedule>,
}

/// What this node last heard from a decider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heard {
    /// The decider.
    pub from: String,
    /// Its term.
    pub term: u64,
    /// When.
    pub at: Instant,
}

/// The decider's link to one member.
#[derive(Debug, Default)]
struct Link {
    fit: ClockFit,
    in_flight: bool,
    unsupported_until: Option<Instant>,
}

/// The last plan of one key on a member.
#[derive(Debug, Clone)]
struct PlanEntry {
    /// As it came.
    wire: WirePlan,
    /// The schedule it gave.
    schedule: Option<Schedule>,
    /// When it came.
    at: Instant,
    /// The same, Unix milliseconds (for the file).
    seen_ms: u64,
}

#[derive(Debug, Default)]
struct MemberSide {
    /// The last plan per key.
    plans: HashMap<String, PlanEntry>,
    heard: Option<Heard>,
    /// Keys whose schedule this node replaced by a hold because no decider spoke for
    /// [`runtime::NO_DECIDER_HOLD`]; a plan that comes in takes them back.
    held: HashSet<String>,
    /// Per key: the moves of the group target this node was told of (a plan that came in with
    /// a coordinated change of a new generation).
    retargets: HashMap<String, u64>,
}

/// See the module documentation. Cheap to share inside the cluster service.
#[derive(Debug, Default)]
pub struct Align {
    streams: RwLock<Option<Arc<dyn AlignStreams>>>,
    member: Mutex<MemberSide>,
    links: Mutex<HashMap<String, Link>>,
    /// The decider, while this node is the controller.
    decider: Mutex<Option<runtime::DeciderSide>>,
    /// `<data_dir>/align/plans.json` (none in unit tests that do not need it).
    store: Option<store::Store>,
    /// What the file held when this node started.
    loaded: Mutex<store::Saved>,
    /// The states of the streams over time (the events, `last_change`).
    watch: Mutex<events::Watch>,
}

/// Clears the in-flight mark of a link when the exchange ends, however it ends.
struct InFlight<'a> {
    align: &'a Align,
    peer: &'a str,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if let Some(l) = self.align.links().get_mut(self.peer) {
            l.in_flight = false;
        }
    }
}

impl Align {
    /// No streams yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// No streams yet; the plans are kept in `<data_dir>/align/plans.json`, which is read now.
    #[must_use]
    pub fn in_data_dir(data_dir: &Path) -> Self {
        let store = store::Store::new(data_dir);
        let loaded = store.load();
        Self {
            store: Some(store),
            loaded: Mutex::new(loaded),
            ..Self::default()
        }
    }

    fn decider(&self) -> std::sync::MutexGuard<'_, Option<runtime::DeciderSide>> {
        self.decider.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn links(&self) -> std::sync::MutexGuard<'_, HashMap<String, Link>> {
        self.links.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn member(&self) -> std::sync::MutexGuard<'_, MemberSide> {
        self.member.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn watch(&self) -> std::sync::MutexGuard<'_, events::Watch> {
        self.watch.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many moves of the group target of `key` this node was told of since it started.
    #[must_use]
    pub fn retargets_of(&self, key: &str) -> u64 {
        self.member().retargets.get(key).copied().unwrap_or(0)
    }

    /// Sets the aligned streams of this node (the wiring, on start and reload).
    pub fn set_streams(&self, streams: Option<Arc<dyn AlignStreams>>) {
        *self.streams.write().unwrap_or_else(PoisonError::into_inner) = streams;
    }

    /// The aligned streams of this node.
    #[must_use]
    pub fn local(&self) -> Option<Arc<dyn AlignStreams>> {
        self.streams
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// What this node last heard from a decider.
    #[must_use]
    pub fn heard(&self) -> Option<Heard> {
        self.member().heard.clone()
    }

    pub(crate) fn member_heard(&self, request: &ExchangeRequest, from: &str, at: Instant) {
        self.member().heard = Some(Heard {
            from: from.to_owned(),
            term: request.term,
            at,
        });
    }

    /// Hands received plans to the streams. A plan whose wire form is the one received before
    /// keeps the schedule made of it then, so the conversion does not nudge a running buffer.
    /// A key the plans do not mention keeps the schedule it has (a decider that waits to take
    /// over sends nothing for it).
    pub(crate) fn apply(&self, streams: &dyn AlignStreams, plans: Vec<MemberPlan>) {
        let mut out = Vec::with_capacity(plans.len());
        {
            let at = Instant::now();
            let seen_ms = crate::peer::auth::now_ms();
            let mut member = self.member();
            for p in plans {
                let key = p.wire.key.clone();
                let held = member.held.remove(&key);
                let schedule = match member.plans.get_mut(&key) {
                    Some(e) if e.wire == p.wire && !held => {
                        e.at = at;
                        e.seen_ms = seen_ms;
                        e.schedule
                    }
                    old => {
                        let moved = old.is_some_and(|e| e.wire.generation != p.wire.generation)
                            && p.wire.next.is_some();
                        if moved {
                            *member.retargets.entry(key.clone()).or_default() += 1;
                        }
                        member.plans.insert(
                            key.clone(),
                            PlanEntry {
                                wire: p.wire,
                                schedule: p.schedule,
                                at,
                                seen_ms,
                            },
                        );
                        p.schedule
                    }
                };
                out.push((key, schedule));
            }
        }
        for (key, schedule) in out {
            streams.apply(&key, schedule);
        }
    }

    /// The set of every key this node knows, as the last plan describes it: the target and
    /// the members with their lags, states and buffers. On the controller the decider's own
    /// table (every member, also for keys it does not run itself).
    #[must_use]
    pub fn sets(&self) -> Vec<WirePlan> {
        // A decider that waits to take over has no table yet: the last plans stand.
        if let Some(side) = self.decider().as_ref()
            && !side.sets.is_empty()
        {
            return side.sets.clone();
        }
        let mut sets: Vec<WirePlan> = self
            .member()
            .plans
            .values()
            .map(|e| e.wire.clone())
            .collect();
        sets.sort_by(|a, b| a.key.cmp(&b.key));
        sets
    }

    /// How long ago a plan for `key` came in, if one did.
    #[must_use]
    pub fn plan_age(&self, key: &str) -> Option<std::time::Duration> {
        let at = self.member().plans.get(key)?.at;
        Some(Instant::now().saturating_duration_since(at))
    }

    /// Whether this node runs the decider now.
    #[must_use]
    pub fn is_decider(&self) -> bool {
        self.decider().is_some()
    }

    /// What this node would persist now: the last plan of every key it received.
    fn saved(&self) -> store::Saved {
        let mut saved = store::Saved::default();
        for (key, e) in &self.member().plans {
            if let Some(k) = store::Saved::of_plan(&e.wire, e.seen_ms) {
                saved.keys.insert(key.clone(), k);
            }
        }
        saved
    }

    /// Writes `plans.json` when it changed (at most once a minute unless `force`, which the
    /// shutdown sets). The file keeps keys this run has not heard of, so a stream that is
    /// off for a while does not lose its table (it expires by itself).
    pub fn persist(&self, force: bool) {
        let Some(store) = &self.store else {
            return;
        };
        let mut saved = self
            .loaded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let now_ms = crate::peer::auth::now_ms();
        saved
            .keys
            .retain(|_, k| now_ms.saturating_sub(k.seen_ms) <= store::MAX_AGE_MS);
        saved.keys.extend(self.saved().keys);
        store.save(&saved, Instant::now(), force);
    }

    /// What the decider is given for `key` when it starts: the plans this node received
    /// (fresher than the file), else the file of the start.
    fn restored_tables(&self) -> HashMap<String, decider::Restored> {
        let now_ms = crate::peer::auth::now_ms();
        let mut saved = self
            .loaded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        saved.keys.extend(self.saved().keys);
        saved
            .keys
            .keys()
            .filter_map(|k| Some((k.clone(), saved.restored(k, now_ms)?)))
            .collect()
    }

    /// Replaces the schedules of keys whose last plan is older than
    /// [`runtime::NO_DECIDER_HOLD`] by one that holds the delay each stream has now: no
    /// decider has spoken for ten minutes, so the members stop following a plan whose rate
    /// nobody keeps correct.
    pub fn hold_without_decider(&self, now: Instant) {
        let Some(streams) = self.local() else {
            return;
        };
        let stale: Vec<String> = {
            let member = self.member();
            member
                .plans
                .iter()
                .filter(|(key, e)| {
                    e.schedule.is_some()
                        && now.saturating_duration_since(e.at) >= runtime::NO_DECIDER_HOLD
                        && !member.held.contains(*key)
                })
                .map(|(k, _)| k.clone())
                .collect()
        };
        if stale.is_empty() {
            return;
        }
        for local in streams.streams() {
            if !stale.contains(&local.key) {
                continue;
            }
            let Some(hold) = runtime::hold_schedule(&local) else {
                continue;
            };
            tracing::warn!(
                key = %local.key,
                stream = %local.stream,
                "no alignment decider for ten minutes: holding the current delay"
            );
            self.member().held.insert(local.key.clone());
            streams.apply(&local.key, Some(hold));
        }
    }

    /// The clock estimate of member `peer` at `at_us` (decider clock), if it has one.
    #[must_use]
    pub fn clock_of(&self, peer: &str, at_us: i64) -> Option<Estimate> {
        self.links().get(peer)?.fit.estimate(at_us)
    }

    /// Forgets the links of nodes that are no longer members.
    pub fn retain_links(&self, keep: impl Fn(&str) -> bool) {
        self.links().retain(|id, _| keep(id));
    }

    /// The exchange with the decider's own streams: the same conversions with the identity
    /// clock, no network.
    pub fn local_exchange(&self, own_id: &str, plans: &[Plan]) -> Vec<MemberFacts> {
        let Some(streams) = self.local() else {
            return Vec::new();
        };
        let now = Now::take();
        let clock = Estimate::identity(now.us);
        let received = plans
            .iter()
            .map(|p| {
                let wire = wire_plan(&clock, p);
                MemberPlan {
                    schedule: schedule_of(&now, &wire),
                    wire,
                }
            })
            .collect();
        self.apply(streams.as_ref(), received);
        let mut list = streams.streams();
        list.sort_by(|a, b| a.key.cmp(&b.key));
        list.iter()
            .map(|l| member_facts(own_id, &clock, &wire_facts(&now, l)))
            .collect()
    }

    /// One exchange with member `peer` in controller term `term`: sends `plans` (decider
    /// clock), pages until everything went both ways, and returns the member's facts in the
    /// decider clock. See [`exchange`] for the rules.
    pub async fn exchange(
        &self,
        svc: &ClusterService,
        peer: &str,
        term: u64,
        plans: &[Plan],
    ) -> Result<Exchanged, ExchangeError> {
        let Some(url) = svc.current().node(peer).map(|n| n.url.clone()) else {
            return Err(ExchangeError::UnknownNode);
        };
        {
            let mut links = self.links();
            let link = links.entry(peer.to_owned()).or_default();
            if link.in_flight {
                return Err(ExchangeError::InFlight);
            }
            if link.unsupported_until.is_some_and(|u| Instant::now() < u) {
                return Err(ExchangeError::Unsupported);
            }
            link.in_flight = true;
            link.unsupported_until = None;
        }
        let _guard = InFlight { align: self, peer };
        let path = format!("{PREFIX}{}", exchange::ROUTE);
        let mut plan_pages: Option<VecDeque<Vec<WirePlan>>> = None;
        let mut facts: Vec<MemberFacts> = Vec::new();
        let mut after: Option<String> = None;
        let mut page = 0u32;
        loop {
            let sent_us = clock::now_us();
            if plan_pages.is_none()
                && let Some(clock) = self.clock_of(peer, sent_us)
            {
                plan_pages =
                    Some(pages(plans.iter().map(|p| wire_plan(&clock, p)).collect()).into());
            }
            let body = ExchangeRequest {
                term,
                page,
                clock_us: sent_us,
                after: after.clone(),
                plans: plan_pages
                    .as_mut()
                    .and_then(VecDeque::pop_front)
                    .unwrap_or_default(),
            };
            let call = svc.call(
                peer,
                &url,
                &path,
                crate::peer::CONTROL_BODY_LIMIT,
                PAGE_TIMEOUT,
            );
            let answer = svc
                .client()
                .post_json::<_, ExchangeAnswer>(&call, &body)
                .await;
            let received_us = clock::now_us();
            let answer = match answer {
                Ok((a, _)) => a,
                Err(e) => {
                    if e.signed_status() == Some(404) {
                        if let Some(l) = self.links().get_mut(peer) {
                            l.unsupported_until = Some(Instant::now() + UNSUPPORTED_RETRY);
                        }
                        return Err(ExchangeError::Unsupported);
                    }
                    return Err(ExchangeError::Failed(super::describe_fetch(&e)));
                }
            };
            let clock = {
                let mut links = self.links();
                let link = links.entry(peer.to_owned()).or_default();
                link.fit.add(sent_us, answer.clock_us, received_us);
                link.fit.estimate(received_us)
            };
            let Some(clock) = clock else {
                return Err(ExchangeError::Failed(
                    "the answer's round trip is negative".to_owned(),
                ));
            };
            if let Some(last) = answer.facts.last() {
                after = Some(last.key.clone());
            }
            facts.extend(answer.facts.iter().map(|f| member_facts(peer, &clock, f)));
            page += 1;
            let plans_left = match &plan_pages {
                Some(q) => !q.is_empty(),
                None => !plans.is_empty(),
            };
            if !(answer.more || plans_left) || page >= MAX_PAGES {
                return Ok(Exchanged {
                    facts,
                    clock,
                    pages: page,
                });
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! A fake set of aligned streams for the tests.

    use super::*;

    /// Streams whose status the test sets and whose applied schedules it reads.
    #[derive(Debug, Default)]
    pub struct FakeStreams {
        pub streams: Mutex<Vec<LocalStream>>,
        pub applied: Mutex<Vec<(String, Option<Schedule>)>>,
    }

    impl AlignStreams for FakeStreams {
        fn streams(&self) -> Vec<LocalStream> {
            self.streams.lock().unwrap().clone()
        }

        fn apply(&self, key: &str, schedule: Option<Schedule>) {
            self.applied
                .lock()
                .unwrap()
                .push((key.to_owned(), schedule));
            for s in self.streams.lock().unwrap().iter_mut() {
                if s.key == key {
                    s.schedule = schedule;
                }
            }
        }
    }
}
