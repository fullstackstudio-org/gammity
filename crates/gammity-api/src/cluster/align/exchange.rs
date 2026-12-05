//! `POST /cluster/v1/align/exchange`: once a second the decider sends every member the plans
//! of its channels and gets the member's facts back; the same round trip feeds the clock fit.
//!
//! # Wire format
//!
//! Request ([`ExchangeRequest`]): `{ term, page, clock_us, plans: [...] }`; answer
//! ([`ExchangeAnswer`]): `{ clock_us, facts: [...], more }`. Moments travel in the **member's**
//! cluster clock (microseconds): the decider converts its plans before sending and the facts
//! after receiving, with the offset it fitted ([`super::clockfit`]). The answer's `clock_us`
//! is the member's clock when it took the request. Both directions are paged so no body
//! exceeds [`crate::peer::CONTROL_BODY_LIMIT`]: page `n` of a request carries the `n`-th slice
//! of the plans and asks for the member's channels after the align key `after` (the last one it
//! got), an answer carries as many channels in key order as fit, and the decider asks for
//! pages until it sent every plan and the member says no `more`. The cursor keeps the pages
//! of facts apart even when the facts grow between two pages (a plan applied in between). Unknown fields are ignored in both directions, so later stages can add fields.
//!
//! Samples travel by kind: keyframe samples in `samples` (what stage 1 knows), samples of the
//! PCR grid (radio, channels passed on scrambled) in `pcr_samples`, which a decider of stage 1
//! ignores. Such a decider therefore never matches a channel by its PCR samples (the channel
//! stays `no_plan` on the members and plays with its floor) instead of taking PCR samples
//! for keyframes.
//!
//! # Member side
//!
//! A member accepts plans only from the node it holds for controller, in that node's current
//! or a newer term (`409` otherwise, unsigned bodies never get here). In a hot-standby pair
//! it accepts them only from its peer while the peer is heard and active and this node is
//! not (`409 not_decider` otherwise). It converts plan moments
//! to its own `Instant`s at hand-over and gives them to the streams by align key; a key it
//! does not run is ignored. A plan whose wire form did not change keeps the schedule it gave
//! before, so the conversion does not nudge a running buffer every second.
//!
//! # Decider side
//!
//! [`super::Align::exchange`] runs the pages to one member. At most one exchange is in flight
//! per member (a second call returns [`ExchangeError::InFlight`] at once), each call is bounded
//! by its own timeout, so a slow member never delays the others when the caller runs one
//! task per member. A member that answers `404` does not know the route (an older version): it
//! is `unsupported` and asked again only after [`UNSUPPORTED_RETRY`].

use std::time::Duration;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use gammity_core::align::{
    AlignReason, AlignState, AlignStatus, Anchor as CoreAnchor, Facts, PlayoutCounters, SampleKind,
    Schedule,
};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::clockfit::Estimate;
use super::plan::{
    Anchor, Applied, Counters, MemberFacts, MemberRow, Plan, Policy, Sample, parse_reason,
    parse_state,
};
use super::{LocalStream, MemberPlan};
use crate::cluster::{ClusterService, clock};
use crate::peer::{CONTROL_BODY_LIMIT, refuse};

/// The route under `/cluster/v1`.
pub const ROUTE: &str = "/align/exchange";
/// Bytes of a page's entries; the rest of the limit is left for the envelope.
pub const PAGE_BUDGET: usize = CONTROL_BODY_LIMIT - 4 * 1024;
/// Most pages of one exchange (in either direction).
pub const MAX_PAGES: u32 = 64;
/// Longest one page may take.
pub const PAGE_TIMEOUT: Duration = Duration::from_millis(900);
/// A member that does not know the route is asked again after this long.
pub const UNSUPPORTED_RETRY: Duration = Duration::from_secs(30);
/// Most rows of the member table a plan carries.
pub const MAX_MEMBER_ROWS: usize = 64;
/// Most samples a fact carries of each kind (the last six keyframes or grid packets).
pub const MAX_SAMPLES: usize = 6;

// ---- the wire -----------------------------------------------------------------------------

/// The body of `POST /cluster/v1/align/exchange`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExchangeRequest {
    /// The controller term of the decider.
    pub term: u64,
    /// The page (0 first).
    #[serde(default)]
    pub page: u32,
    /// The decider's clock when it sent the request, microseconds.
    pub clock_us: i64,
    /// Facts are asked for the channels whose align key sorts after this one (the last key of
    /// the previous page); absent: from the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    /// Plans of this page, moments in the member's clock.
    #[serde(default)]
    pub plans: Vec<WirePlan>,
}

/// The answer of `POST /cluster/v1/align/exchange`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExchangeAnswer {
    /// The member's clock when it took the request, microseconds.
    pub clock_us: i64,
    /// Facts of this page, moments in the member's clock.
    #[serde(default)]
    pub facts: Vec<WireFacts>,
    /// Whether the member has another page of facts.
    #[serde(default)]
    pub more: bool,
}

/// An anchor on the wire, in the member's clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireAnchor {
    /// Source PTS (33-bit, 90 kHz).
    pub pts: u64,
    /// Its moment, microseconds.
    pub at_us: i64,
    /// Rate correction, parts per billion.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rate_ppb: i64,
}

/// A next anchor on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireNext {
    /// The PTS from which it holds.
    pub from_pts: u64,
    /// The anchor.
    pub anchor: WireAnchor,
}

/// One row of the member table of a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireMember {
    /// The node.
    pub node: String,
    /// Its state as the decider sees it.
    pub state: String,
    /// Why it is not aligned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Its lag behind the earliest member, microseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lag_us: Option<i64>,
    /// Its buffer, microseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_us: Option<i64>,
    /// Its error against the plan, microseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_us: Option<i64>,
    /// Its smallest buffer, microseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floor_us: Option<i64>,
    /// Its largest buffer, microseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_us: Option<i64>,
    /// Whether it answered the decider's last exchange.
    #[serde(default)]
    pub present: bool,
    /// The bound of the error of its clock against the decider's, microseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_bound_us: Option<i64>,
}

/// The plan of one channel on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WirePlan {
    /// The align key.
    pub key: String,
    /// The generation.
    pub generation: u64,
    /// The anchor in force; absent: no plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<WireAnchor>,
    /// A coordinated change: the anchor that holds from `from_pts` on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<WireNext>,
    /// Added to the member's source PTS (stage 3a).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pts_shift: i64,
    /// The member's state as the decider sees it.
    #[serde(default)]
    pub state: String,
    /// Why it is not aligned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The time it lacks or is beyond, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_ms: Option<u64>,
    /// The group target (lag of the group behind the earliest member), microseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_us: Option<i64>,
    /// The members of the set.
    #[serde(default)]
    pub members: Vec<WireMember>,
}

/// One keyframe (or packet of the PCR grid) on the wire; its kind is the list it is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireSample {
    /// Source PTS (keyframe) or source PCR base (grid packet).
    pub pts: u64,
    /// The digest, 16 hex digits.
    #[serde(with = "hex64")]
    pub digest: u64,
    /// Its arrival on the live edge, member clock, microseconds.
    pub arrival_us: i64,
}

/// The live edge on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireEdge {
    /// Source PTS.
    pub pts: u64,
    /// Its arrival, member clock, microseconds.
    pub at_us: i64,
}

/// The plan a member applies, on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireApplied {
    /// Its generation.
    pub generation: u64,
    /// The anchor in force.
    pub anchor: WireAnchor,
    /// The next anchor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<WireNext>,
    /// The shift of the plan it applies (stage 3a).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pts_shift: i64,
}

/// The policy of a channel on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WirePolicy {
    /// `auto` or `manual`.
    pub retarget: RetargetWire,
    /// `raise_after_s`.
    pub raise_after_s: u32,
    /// `tolerance_ms`.
    pub tolerance_ms: u32,
}

/// `retarget` on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetargetWire {
    /// The target may rise by itself.
    Auto,
    /// Only on request.
    Manual,
}

/// Counters on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WireCounters {
    /// Steps that made the output wait.
    #[serde(default)]
    pub steps_wait: u64,
    /// Steps that skipped content.
    #[serde(default)]
    pub steps_drop: u64,
    /// Gaps of missing content.
    #[serde(default)]
    pub gaps: u64,
}

/// The facts of one channel on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireFacts {
    /// The align key.
    pub key: String,
    /// The member's stream id.
    pub stream: String,
    /// The state of its buffer.
    pub state: String,
    /// Why it is not aligned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The time behind or beyond, milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_ms: Option<u64>,
    /// The input on air.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    /// For a `gammity` input on air: the nodes and groups it pulls from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fed_from: Vec<String>,
    /// The last keyframes, oldest first.
    #[serde(default)]
    pub samples: Vec<WireSample>,
    /// The last packets of the PCR grid, oldest first (a channel without clear video). Not
    /// in `samples`, so a decider that does not know them does not take them for keyframes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pcr_samples: Vec<WireSample>,
    /// The live edge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge: Option<WireEdge>,
    /// Smallest buffer, microseconds.
    pub floor_us: u64,
    /// Largest buffer, microseconds.
    pub max_us: u64,
    /// Buffer now, microseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_us: Option<u64>,
    /// Buffer the plan asks, microseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_delay_us: Option<u64>,
    /// Against the plan, microseconds (positive: later).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_us: Option<i64>,
    /// Bytes held.
    #[serde(default)]
    pub buffer_bytes: u64,
    /// The plan it applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied: Option<WireApplied>,
    /// Its policy.
    pub policy: WirePolicy,
    /// Counters.
    #[serde(default)]
    pub counters: WireCounters,
    /// The member applies the `pts_shift` of its plans everywhere (stage 3a). A member that
    /// does not say so is only given plans without a shift.
    #[serde(default, skip_serializing_if = "is_false")]
    pub applies_pts_shift: bool,
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
fn is_zero(v: &i64) -> bool {
    *v == 0
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
fn is_false(v: &bool) -> bool {
    !*v
}

mod hex64 {
    use serde::{Deserialize, Deserializer, Serializer};

    #[allow(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's `with` passes a reference"
    )]
    pub fn serialize<S: Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format!("{v:016x}"))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        let text = String::deserialize(d)?;
        u64::from_str_radix(&text, 16).map_err(serde::de::Error::custom)
    }
}

// ---- clocks -------------------------------------------------------------------------------

/// One moment on both clocks of this node: the cluster clock (microseconds) and the
/// `Instant` the streams use.
#[derive(Debug, Clone, Copy)]
pub struct Now {
    /// The `Instant`.
    pub instant: Instant,
    /// The cluster clock, microseconds.
    pub us: i64,
}

fn micros(d: Duration) -> i64 {
    i64::try_from(d.as_micros()).unwrap_or(i64::MAX)
}

impl Now {
    /// The moment now.
    #[must_use]
    pub fn take() -> Self {
        Self {
            instant: Instant::now(),
            us: clock::now_us(),
        }
    }

    /// An `Instant` on the cluster clock.
    #[must_use]
    pub fn us_of(&self, at: Instant) -> i64 {
        if at >= self.instant {
            self.us.saturating_add(micros(at - self.instant))
        } else {
            self.us.saturating_sub(micros(self.instant - at))
        }
    }

    /// A moment of the cluster clock as an `Instant`.
    #[must_use]
    pub fn instant_of(&self, us: i64) -> Instant {
        let d = us.saturating_sub(self.us);
        let span = Duration::from_micros(d.unsigned_abs());
        if d >= 0 {
            self.instant + span
        } else {
            self.instant.checked_sub(span).unwrap_or(self.instant)
        }
    }
}

// ---- member side: wire <-> stream ---------------------------------------------------------

fn core_anchor(now: &Now, a: &WireAnchor) -> CoreAnchor {
    CoreAnchor {
        pts: a.pts,
        at: now.instant_of(a.at_us),
        rate_ppb: a.rate_ppb,
    }
}

fn wire_of_core(now: &Now, a: &CoreAnchor) -> WireAnchor {
    WireAnchor {
        pts: a.pts,
        at_us: now.us_of(a.at),
        rate_ppb: a.rate_ppb,
    }
}

/// The schedule of a wire plan, with moments made `Instant`s at `now`; `None` for a plan
/// without an anchor.
#[must_use]
pub fn schedule_of(now: &Now, plan: &WirePlan) -> Option<Schedule> {
    let anchor = plan.anchor.as_ref()?;
    Some(Schedule {
        generation: plan.generation,
        anchor: core_anchor(now, anchor),
        pts_shift: plan.pts_shift,
        next: plan
            .next
            .as_ref()
            .map(|n| (n.from_pts, core_anchor(now, &n.anchor))),
    })
}

fn us_of_duration(d: Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap_or(u64::MAX)
}

/// The wire facts of one local stream, moments made cluster-clock microseconds at `now`.
#[must_use]
pub fn wire_facts(now: &Now, stream: &LocalStream) -> WireFacts {
    let status: &AlignStatus = &stream.status;
    let facts: &Facts = &status.facts;
    let samples = |kind: SampleKind| -> Vec<WireSample> {
        let of_kind: Vec<_> = facts.samples.iter().filter(|s| s.kind == kind).collect();
        let skip = of_kind.len().saturating_sub(MAX_SAMPLES);
        of_kind[skip..]
            .iter()
            .map(|s| WireSample {
                pts: s.pts,
                digest: s.digest,
                arrival_us: now.us_of(s.arrival),
            })
            .collect()
    };
    let PlayoutCounters {
        steps_wait,
        steps_drop,
        gaps,
        ..
    } = facts.counters;
    WireFacts {
        key: stream.key.clone(),
        stream: stream.stream.clone(),
        state: facts.state.as_str().to_owned(),
        reason: facts.reason.map(|r| r.as_str().to_owned()),
        reason_ms: facts.reason_ms,
        input: status.input.clone(),
        fed_from: status.fed_from.clone(),
        samples: samples(SampleKind::Keyframe),
        pcr_samples: samples(SampleKind::Pcr),
        edge: facts.edge.map(|e| WireEdge {
            pts: e.pts,
            at_us: now.us_of(e.at),
        }),
        floor_us: us_of_duration(facts.floor),
        max_us: us_of_duration(facts.max),
        delay_us: facts.delay.map(us_of_duration),
        target_delay_us: facts.target_delay.map(us_of_duration),
        error_us: facts.error_ns.map(|ns| ns / 1000),
        buffer_bytes: u64::try_from(facts.buffer_bytes).unwrap_or(u64::MAX),
        applied: stream.schedule.as_ref().map(|s| WireApplied {
            generation: s.generation,
            anchor: wire_of_core(now, &s.anchor),
            next: s.next.as_ref().map(|(from, a)| WireNext {
                from_pts: *from,
                anchor: wire_of_core(now, a),
            }),
            pts_shift: s.pts_shift,
        }),
        policy: WirePolicy {
            retarget: if stream.policy.auto {
                RetargetWire::Auto
            } else {
                RetargetWire::Manual
            },
            raise_after_s: stream.policy.raise_after_s,
            tolerance_ms: stream.policy.tolerance_ms,
        },
        counters: WireCounters {
            steps_wait,
            steps_drop,
            gaps,
        },
        applies_pts_shift: true,
    }
}

// ---- decider side: plan <-> wire ----------------------------------------------------------

fn wire_anchor(clock: &Estimate, a: &Anchor) -> WireAnchor {
    WireAnchor {
        pts: a.pts,
        at_us: clock.to_peer(a.at_us),
        rate_ppb: clock.rate_to_peer(a.rate_ppb),
    }
}

fn plan_anchor(clock: &Estimate, a: &WireAnchor) -> Anchor {
    Anchor {
        pts: a.pts,
        at_us: clock.from_peer(a.at_us),
        rate_ppb: clock.rate_from_peer(a.rate_ppb),
    }
}

fn opt_str<T>(v: Option<T>, name: fn(T) -> &'static str) -> Option<String> {
    v.map(|v| name(v).to_owned())
}

/// A plan in the decider's clock as the wire plan for the member whose clock is `clock`.
#[must_use]
pub fn wire_plan(clock: &Estimate, plan: &Plan) -> WirePlan {
    WirePlan {
        key: plan.key.clone(),
        generation: plan.generation,
        anchor: plan.anchor.as_ref().map(|a| wire_anchor(clock, a)),
        next: plan.next.as_ref().map(|(from, a)| WireNext {
            from_pts: *from,
            anchor: wire_anchor(clock, a),
        }),
        pts_shift: plan.pts_shift,
        state: plan.state.as_str().to_owned(),
        reason: opt_str(plan.reason, AlignReason::as_str),
        reason_ms: plan.reason_ms,
        target_us: plan.target_us,
        members: plan
            .members
            .iter()
            .take(MAX_MEMBER_ROWS)
            .map(|m: &MemberRow| WireMember {
                node: m.node.clone(),
                state: m.state.as_str().to_owned(),
                reason: opt_str(m.reason, AlignReason::as_str),
                lag_us: m.lag_us,
                delay_us: m.delay_us,
                error_us: m.error_us,
                floor_us: m.floor_us,
                max_us: m.max_us,
                present: m.present,
                clock_bound_us: m.clock_bound_us,
            })
            .collect(),
    }
}

fn us_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// Wire facts of member `node`, whose clock is `clock`, in the decider's clock.
#[must_use]
pub fn member_facts(node: &str, clock: &Estimate, f: &WireFacts) -> MemberFacts {
    MemberFacts {
        node: node.to_owned(),
        key: f.key.clone(),
        stream: f.stream.clone(),
        state: parse_state(&f.state).unwrap_or(AlignState::NoPlan),
        reason: f.reason.as_deref().and_then(parse_reason),
        reason_ms: f.reason_ms,
        input: f.input.clone(),
        fed_from: f.fed_from.clone(),
        samples: {
            let of = |list: &[WireSample], kind| {
                list.iter()
                    .take(MAX_SAMPLES * 4)
                    .map(move |s| Sample {
                        kind,
                        pts: s.pts,
                        digest: s.digest,
                        arrival_us: clock.from_peer(s.arrival_us),
                    })
                    .collect::<Vec<_>>()
            };
            let mut all = of(&f.samples, SampleKind::Keyframe);
            all.extend(of(&f.pcr_samples, SampleKind::Pcr));
            // Oldest first, as one list (the kinds mix only where a channel changed kind).
            all.sort_by_key(|s| s.arrival_us);
            all
        },
        edge: f.edge.map(|e| (e.pts, clock.from_peer(e.at_us))),
        floor_us: us_i64(f.floor_us),
        max_us: us_i64(f.max_us),
        delay_us: f.delay_us.map(us_i64),
        target_delay_us: f.target_delay_us.map(us_i64),
        error_us: f.error_us,
        buffer_bytes: f.buffer_bytes,
        applied: f.applied.as_ref().map(|a| Applied {
            generation: a.generation,
            anchor: plan_anchor(clock, &a.anchor),
            next: a
                .next
                .as_ref()
                .map(|n| (n.from_pts, plan_anchor(clock, &n.anchor))),
            pts_shift: a.pts_shift,
        }),
        policy: Policy {
            auto: f.policy.retarget == RetargetWire::Auto,
            raise_after_s: f.policy.raise_after_s,
            tolerance_ms: f.policy.tolerance_ms,
        },
        counters: Counters {
            steps_wait: f.counters.steps_wait,
            steps_drop: f.counters.steps_drop,
            gaps: f.counters.gaps,
        },
        clock_bound_us: clock.bound_us,
        clock_drift_err_ppb: clock.drift_err_ppb,
        applies_pts_shift: f.applies_pts_shift,
    }
}

// ---- paging -------------------------------------------------------------------------------

/// Splits `items` into pages of at most [`PAGE_BUDGET`] bytes of JSON each (an item larger
/// than that gets a page of its own).
pub fn pages<T: Serialize>(items: Vec<T>) -> Vec<Vec<T>> {
    let mut out: Vec<Vec<T>> = Vec::new();
    let mut page = Vec::new();
    let mut used = 0;
    for item in items {
        let size = serde_json::to_vec(&item).map_or(PAGE_BUDGET, |v| v.len()) + 1;
        if !page.is_empty() && used + size > PAGE_BUDGET {
            out.push(std::mem::take(&mut page));
            used = 0;
        }
        used += size;
        page.push(item);
    }
    if !page.is_empty() {
        out.push(page);
    }
    out
}

// ---- the route ----------------------------------------------------------------------------

fn conflict(code: &str, message: &str) -> Response {
    refuse(StatusCode::CONFLICT, code, message)
}

/// Why this node does not take plans from `sender` in `term` (`None`: it takes them): in a cluster only from the node it
/// holds for controller, in that term or a newer one; in a hot-standby pair only from the
/// peer while the pair hears it and it says it is active, and never while this node is active
/// itself (the term of a pair names the stint of the active node and is not compared: the
/// roles are the fence). A pair never takes plans from a controller, nor a cluster member
/// from a standby peer.
fn refusal(svc: &ClusterService, sender: &str, term: u64) -> Option<Response> {
    if let Some(sb) = svc.standby() {
        return (sb.active_peer() != Some(sender)).then(|| {
            conflict(
                "not_decider",
                "the sender is not the active node of this hot-standby pair",
            )
        });
    }
    let controller = svc.controller();
    if controller.info().id.as_deref() != Some(sender) {
        return Some(conflict(
            "not_controller",
            "the sender is not the controller this node knows",
        ));
    }
    if let Err(stale) = controller.check_term(term) {
        return Some(conflict("stale_term", &stale.to_string()));
    }
    None
}

/// Handles an exchange of `sender` on the member side; see the module documentation.
pub async fn serve(svc: &ClusterService, sender: &str, body: &[u8]) -> Response {
    // The stamp the decider fits our clock with: as early as possible.
    let now = Now::take();
    let Ok(request) = serde_json::from_slice::<ExchangeRequest>(body) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "invalid",
            "invalid alignment exchange",
        );
    };
    if let Some(refused) = refusal(svc, sender, request.term) {
        return refused;
    }
    let align = svc.align();
    align.member_heard(&request, sender, now.instant);
    let streams = align.local();
    let applied: Vec<MemberPlan> = request
        .plans
        .iter()
        .map(|p| MemberPlan {
            schedule: schedule_of(&now, p),
            wire: p.clone(),
        })
        .collect();
    if let Some(streams) = &streams {
        align.apply(streams.as_ref(), applied);
    }
    let facts = streams.map_or_else(Vec::new, |s| {
        let mut list = s.streams();
        list.retain(|l| request.after.as_ref().is_none_or(|a| l.key > *a));
        list.sort_by(|a, b| a.key.cmp(&b.key));
        list.iter().map(|l| wire_facts(&now, l)).collect()
    });
    let mut pages = pages(facts).into_iter();
    let facts = pages.next().unwrap_or_default();
    let more = pages.next().is_some();
    axum::Json(ExchangeAnswer {
        clock_us: now.us,
        facts,
        more,
    })
    .into_response()
}

/// Why an exchange with a member did not happen or failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExchangeError {
    /// The previous exchange with that member still runs.
    InFlight,
    /// The member does not know the route (an older version); asked again later.
    Unsupported,
    /// The member is not in the cluster config.
    UnknownNode,
    /// The member refused or could not be reached (for people).
    Failed(String),
}

/// What one exchange with a member brought.
#[derive(Debug, Clone)]
pub struct Exchanged {
    /// The member's facts, in the decider's clock.
    pub facts: Vec<MemberFacts>,
    /// The member's clock after the exchange.
    pub clock: Estimate,
    /// Pages exchanged.
    pub pages: u32,
}

#[cfg(test)]
mod tests;
