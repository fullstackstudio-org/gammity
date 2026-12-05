//! The decider's task and the member's fallback.
//!
//! Once a second [`tick`] runs on every node of a cluster that has aligned streams:
//!
//! - **Every node**: writes `plans.json` when it changed ([`super::store`]) and, when no
//!   decider has sent a plan for a key for [`NO_DECIDER_HOLD`], replaces that key's schedule by
//!   one that holds the delay the stream has now ([`hold_schedule`]). Until then a member keeps
//!   its plan: all members play at the rate of the same source, so alignment holds for hours
//!   without a decider.
//! - **The controller**: runs the [`Decider`] over the live view. It exchanges with its own
//!   streams in process and, in one task per member, with every `up` member over the signed
//!   route ([`super::exchange`]); a slow member only delays its own exchange. The decider steps
//!   with the newest facts of every member that answered within [`FACTS_MAX_AGE`]; what it
//!   returns is sent with the next exchange (and re-sent every second: a member whose plan did
//!   not change keeps its schedule untouched). A key the decider has no plan for yet (it waits
//!   to take over) gets nothing, so the members keep what they apply.
//!
//! The decider is made when this node becomes controller in a term and dropped when it stops
//! being it. Its starting knowledge is what this node persisted as a member: the group target
//! and the lags of every member of every set, absent ones included.
//!
//! **A hot-standby pair** (`cluster.standby`) has no controller: there the **active** node
//! decides ([`Decider`] made anew for every stint of being active, [`Who`]) and exchanges with
//! its peer while the pair hears it. A pair never looks at the controller and a cluster never
//! at the standby role, so one stream never has two deciders. A role change hands the decider
//! over the same way a change of controller does: the new active node starts from the plans it
//! received as a member and adopts the plan the members apply (its own streams first: their
//! clock is its own), so the target does not move and nothing is sent until it took over.

use std::collections::HashMap;
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use gammity_core::align::{Anchor, Schedule};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::clockfit::Estimate;
use super::decider::{Decider, Request, RetargetEvent};
use super::exchange::{ExchangeError, WirePlan, wire_plan};
use super::plan::{MemberFacts, Plan};
use super::{Align, LocalStream};
use crate::cluster::{ClusterService, PREFIX, clock};
use crate::dto::NodeState;
use crate::peer::refuse;

/// How often the driver runs.
pub const TICK: Duration = Duration::from_secs(1);
/// Facts older than this no longer count: the member is treated as away.
pub const FACTS_MAX_AGE: Duration = Duration::from_secs(5);
/// One whole exchange (all its pages) with a member may take this long.
pub const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(4);
/// A member whose last plan is older than this holds its current delay.
pub const NO_DECIDER_HOLD: Duration = Duration::from_secs(600);
/// The route a member forwards an operator's retarget request to the decider with.
pub const RETARGET_ROUTE: &str = "/align/retarget";

/// The decider and what goes with it, while this node is the controller.
#[derive(Debug)]
pub(crate) struct DeciderSide {
    /// The controller term it runs in.
    term: u64,
    decider: Decider,
    /// The plans of the last step, by member: sent with the next exchange.
    plans: HashMap<String, Vec<Plan>>,
    /// The newest facts of every member, with the moment they came in.
    facts: HashMap<String, (Instant, Vec<MemberFacts>)>,
    /// Requests that wait for the next step, with who asked.
    requests: Vec<(String, Request, String)>,
    /// Moves of targets the decider made, not yet sent as events.
    events: Vec<RetargetEvent>,
    /// The table of every key after the last step.
    pub(crate) sets: Vec<WirePlan>,
}

impl DeciderSide {
    fn new(term: u64, restored: HashMap<String, super::decider::Restored>) -> Self {
        let mut decider = Decider::new();
        for (key, r) in restored {
            decider.restore(&key, r);
        }
        Self {
            term,
            decider,
            plans: HashMap::new(),
            facts: HashMap::new(),
            requests: Vec::new(),
            events: Vec::new(),
            sets: Vec::new(),
        }
    }
}

/// A schedule that keeps the delay `stream` has now: the picture at the live edge goes out
/// `delay` after it arrived, the rate stays what the plan had. `None` while the stream has
/// seen no content or has no plan.
#[must_use]
pub fn hold_schedule(stream: &LocalStream) -> Option<Schedule> {
    let facts = &stream.status.facts;
    let edge = facts.edge?;
    let delay = facts.delay?;
    let old = stream.schedule?;
    Some(Schedule {
        generation: old.generation + 1,
        anchor: Anchor {
            // The edge is in the member's own PTS, the anchor in the plan's (shifted) PTS.
            pts: old.shifted(edge.pts),
            at: edge.at + delay,
            rate_ppb: old.anchor.rate_ppb,
        },
        pts_shift: old.pts_shift,
        next: None,
    })
}

/// Who decides alignment on this node now, and in which term.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    /// The controller of a cluster, in its controller term.
    Controller(u64),
    /// The active node of a hot-standby pair, in its stint of being active
    /// ([`crate::cluster::standby::Standby::active_stint`]).
    PairActive(u64),
}

impl Who {
    /// Who decides on this node: in a pair the active node (never the controller), elsewhere
    /// the controller. `None`: this node does not decide.
    #[must_use]
    pub fn of(svc: &ClusterService) -> Option<Self> {
        match svc.standby() {
            Some(sb) => sb.active_stint().map(Self::PairActive),
            None => svc.controller().controller_term().map(Self::Controller),
        }
    }

    /// The term the decider runs in and the exchanges carry.
    #[must_use]
    pub fn term(self) -> u64 {
        match self {
            Self::Controller(t) | Self::PairActive(t) => t,
        }
    }
}

/// One run of the driver; see the module documentation. `enabled`: the config has aligned
/// streams (nothing runs, and nothing is kept, without).
pub async fn tick(svc: &ClusterService, enabled: bool) {
    let align = svc.align();
    align.hold_without_decider(Instant::now());
    align.persist(false);
    match Who::of(svc).filter(|_| enabled) {
        Some(who) => decide(svc, who).await,
        None => {
            align.decider().take();
        }
    }
}

/// The members this decider exchanges with over the network: in a pair the peer while it is
/// heard, in a cluster every peer that is `up`.
fn members(svc: &ClusterService, who: Who) -> Vec<String> {
    match (who, svc.standby()) {
        (Who::PairActive(_), Some(sb)) => {
            if sb.peer_up() {
                vec![sb.peer().to_owned()]
            } else {
                Vec::new()
            }
        }
        _ => svc.with_view(|v| {
            v.peers()
                .filter(|(_, p)| p.state == NodeState::Up)
                .map(|(id, _)| id.clone())
                .collect()
        }),
    }
}

/// The decider's part of a tick.
async fn decide(svc: &ClusterService, who: Who) {
    let term = who.term();
    let align = svc.align();
    let own = svc.id().to_owned();
    let peer_plans: HashMap<String, Vec<Plan>> = {
        let fresh = align.decider().as_ref().is_none_or(|s| s.term != term);
        let restored = if fresh {
            align.restored_tables()
        } else {
            HashMap::new()
        };
        let mut guard = align.decider();
        if fresh && guard.as_ref().is_none_or(|s| s.term != term) {
            *guard = Some(DeciderSide::new(term, restored));
        }
        guard.as_ref().map(|s| s.plans.clone()).unwrap_or_default()
    };
    // The streams of this node: no network, the identity clock.
    let mut facts = align.local_exchange(&own, peer_plans.get(&own).map_or(&[], Vec::as_slice));
    let up = members(svc, who);
    for peer in &up {
        let plans = peer_plans.get(peer).cloned().unwrap_or_default();
        let svc = svc.clone();
        let peer = peer.clone();
        tokio::spawn(async move {
            let align = svc.align();
            match tokio::time::timeout(EXCHANGE_TIMEOUT, align.exchange(&svc, &peer, term, &plans))
                .await
            {
                Ok(Ok(done)) => align.store_facts(&peer, term, done.facts),
                Ok(Err(ExchangeError::InFlight | ExchangeError::Unsupported)) => {}
                Ok(Err(e)) => tracing::debug!(node = %peer, "alignment exchange failed: {e:?}"),
                Err(_) => tracing::debug!(node = %peer, "alignment exchange timed out"),
            }
        });
    }
    let now_us = clock::now_us();
    let now = Instant::now();
    let mut guard = align.decider();
    let Some(side) = guard.as_mut() else {
        return;
    };
    if side.term != term {
        return;
    }
    side.facts.retain(|node, (at, _)| {
        up.contains(node) && now.saturating_duration_since(*at) < FACTS_MAX_AGE
    });
    facts.extend(side.facts.values().flat_map(|(_, f)| f.iter().cloned()));
    for (key, request, actor) in side.requests.drain(..) {
        side.decider.request_by(&key, request, &actor);
    }
    let mut plans: HashMap<String, Vec<Plan>> = HashMap::new();
    let mut sets: Vec<WirePlan> = Vec::new();
    let identity = Estimate::identity(now_us);
    for (node, plan) in side.decider.step(now_us, &facts) {
        if !sets.iter().any(|s| s.key == plan.key) {
            sets.push(wire_plan(&identity, &plan));
        }
        plans.entry(node).or_default().push(plan);
    }
    sets.sort_by(|a, b| a.key.cmp(&b.key));
    let moved = side.decider.take_events();
    side.events.extend(moved);
    side.plans = plans;
    side.sets = sets;
}

impl Align {
    /// Keeps the facts a member answered with for the next step of the decider of `term`.
    pub(crate) fn store_facts(&self, node: &str, term: u64, facts: Vec<MemberFacts>) {
        if let Some(side) = self.decider().as_mut()
            && side.term == term
        {
            side.facts.insert(node.to_owned(), (Instant::now(), facts));
        }
    }

    /// The moves of group targets the decider of this node made since the last call (for the
    /// event `align_retarget`).
    pub fn take_retarget_events(&self) -> Vec<RetargetEvent> {
        self.decider()
            .as_mut()
            .map(|side| std::mem::take(&mut side.events))
            .unwrap_or_default()
    }

    /// Queues a request for the decider of this node; `false` when this node runs none.
    pub fn queue_retarget(&self, keys: &[String], request: Request, actor: &str) -> bool {
        let mut guard = self.decider();
        let Some(side) = guard.as_mut() else {
            return false;
        };
        for key in keys {
            tracing::info!(key = %key, ?request, actor = %actor, "alignment retarget requested");
            side.requests.push((key.clone(), request, actor.to_owned()));
        }
        true
    }

    /// An operator's request for `keys`: carried out by the decider of this node, or forwarded
    /// to the node that decides (the controller, or the active node of a pair).
    pub async fn retarget(
        &self,
        svc: &ClusterService,
        keys: &[String],
        request: Request,
        actor: &str,
    ) -> Result<(), RetargetError> {
        let actor = sanitize_actor(actor);
        let actor = actor.as_str();
        if self.queue_retarget(keys, request, actor) {
            return Ok(());
        }
        // The decider: in a pair the active peer, in a cluster the controller.
        let decider = match svc.standby() {
            Some(sb) => sb.active_peer().map(str::to_owned),
            None => svc.controller().info().id,
        };
        let Some(controller) = decider.filter(|id| id != svc.id()) else {
            return Err(RetargetError::NoDecider);
        };
        let Some(node) = svc.current().node(&controller).cloned() else {
            return Err(RetargetError::NoDecider);
        };
        let body = RetargetBody {
            keys: keys.to_vec(),
            action: match request {
                Request::Tighten => RetargetAction::Tighten,
                Request::Fit => RetargetAction::Fit,
            },
            actor: actor.to_owned(),
        };
        let path = format!("{PREFIX}{RETARGET_ROUTE}");
        let call = svc.call(
            &controller,
            &node.url,
            &path,
            crate::peer::CONTROL_BODY_LIMIT,
            Duration::from_secs(5),
        );
        svc.client()
            .post_json::<_, serde_json::Value>(&call, &body)
            .await
            .map(|_| ())
            .map_err(|e| match e.signed_status() {
                Some(409) => RetargetError::NoDecider,
                _ => RetargetError::Failed(crate::cluster::describe_fetch(&e)),
            })
    }
}

/// Why a retarget request did not reach a decider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetargetError {
    /// There is no controller (or it does not run the decider yet).
    NoDecider,
    /// The controller could not be reached or refused (for people).
    Failed(String),
}

/// What an operator asks of a set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetargetAction {
    /// The smallest target inside the most intervals; it may fall.
    Tighten,
    /// The target inside the most intervals, the current one on a tie.
    Fit,
}

/// The body of `POST /cluster/v1/align/retarget`: a member forwards an operator's request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetargetBody {
    /// The align keys.
    pub keys: Vec<String>,
    /// What to do.
    pub action: RetargetAction,
    /// Who asked (for the log and the audit).
    #[serde(default)]
    pub actor: String,
}

/// The longest actor name (in characters) that reaches the log, the audit and the events.
pub const ACTOR_MAX_CHARS: usize = 64;

/// Makes an actor name safe to log: control characters are dropped, surrounding whitespace is
/// trimmed and the name is cut at [`ACTOR_MAX_CHARS`] characters.
#[must_use]
pub fn sanitize_actor(actor: &str) -> String {
    let clean: String = actor.chars().filter(|c| !c.is_control()).collect();
    clean.trim().chars().take(ACTOR_MAX_CHARS).collect()
}

/// The actor of a request that arrived over the cluster link: the (sanitized) name the peer
/// gave, plus the verified node that sent it, so the audit says "actor X via node Y".
#[must_use]
pub fn forwarded_actor(actor: &str, sender: &str) -> String {
    let actor = sanitize_actor(actor);
    let actor = if actor.is_empty() { "unknown" } else { &actor };
    format!("{actor} via {}", sanitize_actor(sender))
}

/// Handles a forwarded request on the controller: `409 not_controller` elsewhere. `sender` is
/// the verified node id of the cluster link, never a field of the body.
pub fn serve_retarget(svc: &ClusterService, sender: &str, body: &[u8]) -> Response {
    let Ok(body) = serde_json::from_slice::<RetargetBody>(body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "invalid",
            "invalid retarget request",
        );
    };
    let request = match body.action {
        RetargetAction::Tighten => Request::Tighten,
        RetargetAction::Fit => Request::Fit,
    };
    let actor = forwarded_actor(&body.actor, sender);
    if !svc.align().queue_retarget(&body.keys, request, &actor) {
        return refuse(
            StatusCode::CONFLICT,
            "not_controller",
            "this node does not run the alignment decider",
        );
    }
    axum::Json(serde_json::json!({ "ok": true })).into_response()
}

#[cfg(test)]
mod tests;
