//! Simulation of cluster alignment (in the style of `election_sim.rs`): one channel on 2 to 8
//! servers with their own lags, clocks (offsets and drift), jitter, losses and returns, input
//! switches, controller changes and a jump of the source timeline. A server may receive the
//! same encode through a hop that restamps it (its PTS moved by a constant, around the wrap;
//! stage 3a), another encode of the channel (other digests), or run a version that does not
//! apply PTS shifts.
//!
//! What runs is the real code of the decider side: [`Decider`], the [`ClockFit`] of every
//! member and the conversions of the exchange ([`wire_plan`], [`member_facts`]). The members
//! are modelled at keyframe level the way the playout buffer places content: a keyframe goes
//! out at the moment its plan names, kept inside the member's window (floor to maximum after
//! its arrival); content far from the plan (another timeline) keeps the delay it had.
//!
//! The invariant: after convergence, the members that are aligned send every keyframe within
//! the tolerance of each other (and in practice within a few milliseconds), and a change of
//! controller moves no target.

#![allow(
    clippy::unwrap_used,
    clippy::too_many_lines,
    clippy::cast_possible_truncation
)]

use std::collections::{BTreeMap, VecDeque};

use gammity_core::align::AlignState;
use gammity_core::align::schedule::{PTS_MASK, pts_add};

use super::align::clockfit::ClockFit;
use super::align::decider::{Decider, GUARD_US, Request};
use super::align::exchange::{
    RetargetWire, WireAnchor, WireApplied, WireCounters, WireFacts, WireNext, WirePolicy,
    WireSample, member_facts, wire_plan,
};
use super::align::plan::{Anchor, Plan, US_PER_S, stretch_us, us_ticks};

const S: i64 = US_PER_S;
const KEY: &str = "news";
/// Seconds after a controller change at which the delays are taken (while the new decider
/// waits for its clocks, and well after it took over and measured the rate again).
pub(crate) const HANDOVER_EARLY_S: i64 = 5;
pub(crate) const HANDOVER_LATE_S: i64 = 250;
/// The tolerance of the members.
const TOLERANCE_US: i64 = 250_000;

/// Deterministic pseudo-random numbers.
#[derive(Debug, Clone)]
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed ^ 0x9e37_79b9_7f4a_7c15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 11
    }

    /// In `lo..hi`.
    pub(crate) fn range(&mut self, lo: i64, hi: i64) -> i64 {
        if hi <= lo {
            return lo;
        }
        lo + i64::try_from(self.next() % u64::try_from(hi - lo).unwrap()).unwrap()
    }
}

/// One keyframe of the source.
#[derive(Debug, Clone, Copy)]
struct Keyframe {
    /// When the source sent it, true time.
    at: i64,
    pts: u64,
    digest: u64,
}

fn digest(timeline: u64, pts: u64) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ timeline;
    for b in pts.to_le_bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The keyframes of a source over `duration` (true time), one every `gop`, its clock off by
/// `ppb`, jumping to a new timeline at each of `jumps`.
fn keyframes(duration: i64, gop: i64, ppb: i64, jumps: &[i64], rng: &mut Rng) -> Vec<Keyframe> {
    let mut out = Vec::new();
    let mut timeline = 1;
    let mut start = 0;
    let mut pts0 = u64::try_from(rng.range(0, 1 << 33)).unwrap() & PTS_MASK;
    let mut at = 0;
    while at < duration {
        if jumps.iter().any(|j| at >= *j && *j > start) {
            timeline += 1;
            start = at;
            pts0 = u64::try_from(rng.range(0, 1 << 33)).unwrap() & PTS_MASK;
        }
        let pts = pts_add(pts0, us_ticks(stretch_us(at - start, ppb)));
        out.push(Keyframe {
            at,
            pts,
            digest: digest(timeline, pts),
        });
        at += gop;
    }
    out
}

/// A member's clock: `offset + (1 + drift) * true`.
#[derive(Debug, Clone, Copy)]
struct Clock {
    offset: i64,
    drift_ppb: i64,
}

impl Clock {
    fn at(&self, t: i64) -> i64 {
        self.offset + stretch_us(t, self.drift_ppb)
    }

    fn true_of(&self, local: i64) -> i64 {
        super::align::plan::unstretch_us(local - self.offset, self.drift_ppb)
    }
}

/// The schedule a member applies, in its clock.
#[derive(Debug, Clone, Copy)]
struct Schedule {
    generation: u64,
    anchor: Anchor,
    next: Option<(u64, Anchor)>,
    pts_shift: i64,
}

impl Schedule {
    /// The moment of the member's PTS `pts` (shifted onto the plan's timeline first).
    fn time_of(&self, pts: u64) -> i64 {
        let pts = pts_add(pts, self.pts_shift);
        match self.next {
            Some((from, a)) if gammity_core::align::schedule::pts_diff(pts, from) >= 0 => {
                a.time_of(pts)
            }
            _ => self.anchor.time_of(pts),
        }
    }
}

/// One server.
#[derive(Debug, Clone)]
struct Node {
    id: String,
    clock: Clock,
    floor: i64,
    max: i64,
    lag: i64,
    input: String,
    alive: bool,
    fed: bool,
    schedule: Option<Schedule>,
    delay: i64,
    state: AlignState,
    error: Option<i64>,
    /// Keyframes received: `(pts, digest, arrival in its clock)`.
    received: Vec<(u64, u64, i64)>,
    /// Keyframes held in the buffer: `(index, pts, arrival in its clock)`.
    held: VecDeque<(usize, u64, i64)>,
    /// Next keyframe to arrive.
    next_kf: usize,
    /// The decider's clock fit of this member.
    fit: ClockFit,
    /// Added to the PTS of every keyframe it receives (a hop that restamps the encode).
    pts_offset: i64,
    /// Another encode: its digests differ.
    encode: u64,
    /// A version that neither reports nor applies PTS shifts.
    legacy: bool,
}

/// What a test sets up.
#[derive(Debug, Clone)]
pub(crate) struct NodeSpec {
    pub lag_s: f64,
    pub floor_s: f64,
    pub max_s: f64,
    pub offset_s: f64,
    pub drift_ppm: i64,
    /// Added to the PTS it receives (90 kHz ticks): the same encode restamped on the way.
    pub pts_offset: i64,
    /// Non-zero: another encode of the channel (other digests).
    pub encode: u64,
    /// A version without PTS shifts.
    pub legacy: bool,
}

/// Something that happens during a run, at a second.
#[derive(Debug, Clone)]
pub(crate) enum Event {
    Down(usize),
    Up(usize),
    /// The node switches to another input with this lag (seconds).
    Switch(usize, f64),
    /// A new decider on a host with this clock offset (seconds) and drift (ppm).
    ControllerChange(f64, i64),
    Request(Request),
    Fed(usize, bool),
    /// The restamping hop of the node restarts with another PTS offset (ticks).
    Restamp(usize, i64),
}

#[derive(Debug, Clone)]
pub(crate) struct Scenario {
    pub seed: u64,
    pub nodes: Vec<NodeSpec>,
    pub seconds: i64,
    pub gop_us: i64,
    pub source_ppm: i64,
    /// One-way network delay range, microseconds.
    pub net_us: (i64, i64),
    /// Arrival jitter, microseconds.
    pub jitter_us: i64,
    /// Seconds at which the source jumps to a new timeline.
    pub jumps_s: Vec<i64>,
    pub events: Vec<(i64, Event)>,
    /// `retarget: manual` on every server.
    pub manual: bool,
}

impl Scenario {
    pub(crate) fn new(seed: u64, nodes: Vec<NodeSpec>, seconds: i64) -> Self {
        Self {
            seed,
            nodes,
            seconds,
            gop_us: 960_000,
            source_ppm: 0,
            net_us: (100, 1_500),
            jitter_us: 500,
            jumps_s: Vec::new(),
            events: Vec::new(),
            manual: false,
        }
    }
}

/// What a run found.
#[derive(Debug, Clone, Default)]
pub(crate) struct Outcome {
    /// Largest spread of the emission of one keyframe over the aligned members, after
    /// convergence.
    pub max_spread_us: i64,
    /// Keyframes compared.
    pub compared: usize,
    /// When the first plan came, seconds.
    pub first_plan_s: Option<i64>,
    /// Group target per second (microseconds), once there is a plan.
    pub targets: Vec<(i64, i64)>,
    /// Moves of the target (per decider).
    pub moves: Vec<i64>,
    /// Last delay of every node (its own view), microseconds.
    pub delays: Vec<i64>,
    /// Last state of every node.
    pub states: Vec<AlignState>,
    /// Delay of every node right before every controller change, [`HANDOVER_EARLY_S`] and
    /// [`HANDOVER_LATE_S`] after it.
    pub handovers: Vec<(Vec<i64>, Vec<i64>, Vec<i64>)>,
    /// Seconds at which an aligned spread exceeded the tolerance.
    pub violations: Vec<(i64, i64)>,
}

fn us(s: f64) -> i64 {
    (s * 1e6).round() as i64
}

/// Runs a scenario.
pub(crate) fn run(sc: &Scenario) -> Outcome {
    let mut rng = Rng::new(sc.seed);
    let duration = sc.seconds * S + 120 * S;
    let jumps: Vec<i64> = sc.jumps_s.iter().map(|j| j * S).collect();
    let kfs = keyframes(duration, sc.gop_us, sc.source_ppm * 1000, &jumps, &mut rng);
    let mut nodes: Vec<Node> = sc
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| Node {
            id: format!("n{i}"),
            clock: Clock {
                offset: us(n.offset_s),
                drift_ppb: n.drift_ppm * 1000,
            },
            floor: us(n.floor_s),
            max: us(n.max_s),
            lag: us(n.lag_s),
            input: "a".to_owned(),
            alive: true,
            fed: false,
            schedule: None,
            delay: us(n.floor_s),
            state: AlignState::NoPlan,
            error: None,
            received: Vec::new(),
            held: VecDeque::new(),
            next_kf: 0,
            fit: ClockFit::new(),
            pts_offset: n.pts_offset,
            encode: n.encode,
            legacy: n.legacy,
        })
        .collect();
    let mut host = Clock {
        offset: 3 * S,
        drift_ppb: 20_000,
    };
    let mut decider = Decider::new();
    let mut plans: BTreeMap<String, Plan> = BTreeMap::new();
    let mut out = Outcome::default();
    // Emissions by keyframe: (node, true moment, aligned).
    let mut emitted: BTreeMap<usize, Vec<(usize, i64, bool)>> = BTreeMap::new();
    let mut converged_at: Option<i64> = None;
    let mut moves_seen = 0;
    let mut pending_handover: Option<(i64, Vec<i64>, Vec<i64>)> = None;
    for second in 0..sc.seconds {
        let t = second * S;
        for (at, event) in &sc.events {
            if *at != second {
                continue;
            }
            match event {
                Event::Down(i) => {
                    nodes[*i].alive = false;
                    nodes[*i].held.clear();
                }
                Event::Up(i) => {
                    let n = &mut nodes[*i];
                    n.alive = true;
                    // Whatever arrived while it was down is skipped.
                    while n.next_kf < kfs.len() && kfs[n.next_kf].at + n.lag < t {
                        n.next_kf += 1;
                    }
                }
                Event::Switch(i, lag) => {
                    let n = &mut nodes[*i];
                    n.lag = us(*lag);
                    n.input = if n.input == "a" { "b" } else { "a" }.to_owned();
                }
                Event::ControllerChange(offset, drift) => {
                    pending_handover =
                        Some((second, nodes.iter().map(|n| n.delay).collect(), Vec::new()));
                    decider = Decider::new();
                    host = Clock {
                        offset: us(*offset),
                        drift_ppb: drift * 1000,
                    };
                    for n in &mut nodes {
                        n.fit = ClockFit::new();
                    }
                    plans.clear();
                    moves_seen = 0;
                }
                Event::Request(r) => decider.request(KEY, *r),
                Event::Fed(i, fed) => nodes[*i].fed = *fed,
                Event::Restamp(i, offset) => nodes[*i].pts_offset = *offset,
            }
        }
        // The exchanges: plans out, facts back.
        let mut facts = Vec::new();
        for n in nodes.iter_mut().filter(|n| n.alive) {
            let there = rng.range(sc.net_us.0, sc.net_us.1);
            let back = rng.range(sc.net_us.0, sc.net_us.1);
            let sent = host.at(t);
            let at_member = t + there;
            if let Some(plan) = plans.get(&n.id)
                && let Some(clock) = n.fit.estimate(sent)
            {
                let wire = wire_plan(&clock, plan);
                let legacy = n.legacy;
                n.schedule = wire.anchor.map(|a| Schedule {
                    generation: wire.generation,
                    anchor: anchor_of(a),
                    next: wire.next.map(|x| (x.from_pts, anchor_of(x.anchor))),
                    pts_shift: if legacy { 0 } else { wire.pts_shift },
                });
            }
            let wire = facts_of(n, sc.manual);
            n.fit
                .add(sent, n.clock.at(at_member), host.at(at_member + back));
            let clock = n.fit.estimate(host.at(at_member + back)).unwrap();
            facts.push(member_facts(&n.id, &clock, &wire));
        }
        let now = host.at(t + 5_000);
        plans = decider.step(now, &facts).into_iter().collect();
        if let Some(target) = decider.target(KEY) {
            out.first_plan_s.get_or_insert(second);
            out.targets.push((second, target.0));
            converged_at.get_or_insert(second + 20);
        }
        let moves = decider.retargets(KEY);
        if moves > moves_seen {
            out.moves.push(second);
            moves_seen = moves;
        }
        // The members play what arrives during this second.
        for (i, n) in nodes.iter_mut().enumerate() {
            while n.next_kf < kfs.len() {
                let kf = kfs[n.next_kf];
                let arrival = kf.at + n.lag + rng.range(0, sc.jitter_us.max(1));
                if arrival >= t + S {
                    break;
                }
                n.next_kf += 1;
                if !n.alive {
                    continue;
                }
                let local = n.clock.at(arrival);
                let pts = pts_add(kf.pts, n.pts_offset);
                let digest = if n.encode == 0 {
                    kf.digest
                } else {
                    digest(n.encode << 32, kf.digest)
                };
                n.received.push((pts, digest, local));
                if n.received.len() > 6 {
                    n.received.remove(0);
                }
                n.held.push_back((n.next_kf - 1, pts, local));
            }
            // What leaves the buffer before the end of this second goes out at the moment the
            // schedule in force names (decided when it leaves, as the playout does).
            let end = n.clock.at(t + S);
            while let Some(&(k, pts, local)) = n.held.front() {
                let (delay, state, error) = place(n, pts, local);
                if local + delay >= end {
                    break;
                }
                n.held.pop_front();
                n.delay = delay;
                n.state = state;
                n.error = error;
                let emit = n.clock.true_of(local + delay);
                emitted
                    .entry(k)
                    .or_default()
                    .push((i, emit, state == AlignState::Aligned));
            }
        }
        if let Some((at, before, early)) = &mut pending_handover {
            let delays: Vec<i64> = nodes.iter().map(|n| n.delay).collect();
            if second == *at + HANDOVER_EARLY_S {
                *early = delays;
            } else if second == *at + HANDOVER_LATE_S {
                out.handovers.push((before.clone(), early.clone(), delays));
                pending_handover = None;
            }
        }
    }
    // The spread of every keyframe over the aligned members.
    for (k, list) in &emitted {
        let Some(conv) = converged_at else {
            continue;
        };
        if kfs[*k].at < conv * S {
            continue;
        }
        let aligned: Vec<i64> = list.iter().filter(|e| e.2).map(|e| e.1).collect();
        if aligned.len() < 2 {
            continue;
        }
        let spread = aligned.iter().max().unwrap() - aligned.iter().min().unwrap();
        out.compared += 1;
        out.max_spread_us = out.max_spread_us.max(spread);
        if spread > TOLERANCE_US {
            out.violations.push((kfs[*k].at / S, spread));
        }
    }
    out.delays = nodes.iter().map(|n| n.delay).collect();
    out.states = nodes.iter().map(|n| n.state).collect();
    out
}

fn anchor_of(a: WireAnchor) -> Anchor {
    Anchor {
        pts: a.pts,
        at_us: a.at_us,
        rate_ppb: a.rate_ppb,
    }
}

fn wire_anchor(a: Anchor) -> WireAnchor {
    WireAnchor {
        pts: a.pts,
        at_us: a.at_us,
        rate_ppb: a.rate_ppb,
    }
}

/// Where a member puts a keyframe that arrived at `local` (its clock): the delay, the state
/// and the error against the plan.
fn place(n: &Node, pts: u64, local: i64) -> (i64, AlignState, Option<i64>) {
    if n.fed {
        return (n.floor, AlignState::FedByMember, None);
    }
    let Some(s) = n.schedule else {
        return (n.floor, AlignState::NoPlan, None);
    };
    let d = s.time_of(pts) - local;
    if d < n.floor - n.max || d > 2 * n.max {
        return (n.delay, AlignState::DifferentSource, None);
    }
    let delay = d.clamp(n.floor, n.max);
    let state = if d < n.floor - TOLERANCE_US {
        AlignState::Behind
    } else if d > n.max + TOLERANCE_US {
        AlignState::Ahead
    } else {
        AlignState::Aligned
    };
    (delay, state, Some(delay - d))
}

/// The facts a member reports at `t` (true time), in its clock.
fn facts_of(n: &Node, manual: bool) -> WireFacts {
    WireFacts {
        key: KEY.to_owned(),
        stream: KEY.to_owned(),
        state: n.state.as_str().to_owned(),
        reason: None,
        reason_ms: None,
        input: Some(n.input.clone()),
        fed_from: if n.fed {
            vec!["origin".to_owned()]
        } else {
            Vec::new()
        },
        samples: n
            .received
            .iter()
            .map(|&(pts, digest, arrival_us)| WireSample {
                pts,
                digest,
                arrival_us,
            })
            .collect(),
        pcr_samples: Vec::new(),
        edge: None,
        floor_us: u64::try_from(n.floor).unwrap(),
        max_us: u64::try_from(n.max).unwrap(),
        delay_us: Some(u64::try_from(n.delay).unwrap()),
        target_delay_us: None,
        error_us: n.error,
        buffer_bytes: 0,
        applied: n.schedule.map(|s| WireApplied {
            generation: s.generation,
            anchor: wire_anchor(s.anchor),
            next: s.next.map(|(from, a)| WireNext {
                from_pts: from,
                anchor: wire_anchor(a),
            }),
            pts_shift: s.pts_shift,
        }),
        policy: WirePolicy {
            retarget: if manual {
                RetargetWire::Manual
            } else {
                RetargetWire::Auto
            },
            raise_after_s: 60,
            tolerance_ms: 250,
        },
        counters: WireCounters::default(),
        applies_pts_shift: !n.legacy,
    }
}

/// A node with lag `lag_s`, window `floor_s..max_s`, a random clock.
pub(crate) fn spec(rng: &mut Rng, lag_s: f64, floor_s: f64, max_s: f64) -> NodeSpec {
    NodeSpec {
        lag_s,
        floor_s,
        max_s,
        offset_s: rng.range(-10_000, 10_000) as f64 / 1000.0,
        drift_ppm: rng.range(-100, 101),
        pts_offset: 0,
        encode: 0,
        legacy: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: i64, b: i64, within: i64) -> bool {
        (a - b).abs() <= within
    }

    #[test]
    fn the_sebas_example_yields_33_21_and_3_seconds() {
        let mut rng = Rng::new(1);
        let nodes = vec![
            spec(&mut rng, 0.0, 3.0, 45.0),
            spec(&mut rng, 12.0, 3.0, 45.0),
            spec(&mut rng, 30.0, 3.0, 45.0),
        ];
        let out = run(&Scenario::new(1, nodes, 180));
        assert!(out.first_plan_s.is_some(), "{out:?}");
        let [a, b, c] = out.delays[..] else { panic!() };
        assert!(close(a, 33 * S, 20_000), "DVB 2 buffers {a} us");
        assert!(close(b, 21 * S, 20_000), "DVB 1 buffers {b} us");
        assert!(close(c, 3 * S, 20_000), "the CDN server buffers {c} us");
        assert!(
            out.states.iter().all(|s| *s == AlignState::Aligned),
            "{out:?}"
        );
        let (_, target) = *out.targets.last().unwrap();
        assert!(close(target, 33 * S, 20_000), "{target}");
        assert!(out.moves.is_empty(), "{:?}", out.moves);
        assert!(out.violations.is_empty(), "{:?}", out.violations);
        assert!(out.max_spread_us < 10_000, "{}", out.max_spread_us);
    }

    /// A random cluster of `n` servers with lags up to 40 s and windows wide enough for
    /// them, clocks with offsets and drift, a server lost and back, an input switch, a
    /// controller change and a jump of the source timeline.
    fn eventful(seed: u64, n: usize) -> Scenario {
        let mut rng = Rng::new(seed);
        let nodes: Vec<NodeSpec> = (0..n)
            .map(|i| {
                let lag = if i == 0 {
                    0.0
                } else {
                    rng.range(0, 40_000) as f64 / 1000.0
                };
                let floor = 2.0 + rng.range(0, 3) as f64;
                spec(&mut rng, lag, floor, 45.0)
            })
            .collect();
        let mut sc = Scenario::new(seed, nodes, 1500);
        sc.source_ppm = rng.range(-100, 101);
        sc.jumps_s = vec![1000];
        let lost = usize::try_from(rng.range(0, i64::try_from(n).unwrap())).unwrap();
        let switch = (lost + 1) % n;
        sc.events = vec![
            (300, Event::Down(lost)),
            (420, Event::Up(lost)),
            (
                550,
                Event::Switch(switch, rng.range(0, 40_000) as f64 / 1000.0),
            ),
            (
                700,
                Event::ControllerChange(
                    rng.range(-5_000, 5_000) as f64 / 1000.0,
                    rng.range(-100, 101),
                ),
            ),
        ];
        sc
    }

    #[test]
    fn aligned_servers_send_every_keyframe_together_through_everything() {
        for seed in 0..24u64 {
            let n = 2 + usize::try_from(seed % 7).unwrap();
            let sc = eventful(seed, n);
            let out = run(&sc);
            assert!(
                out.first_plan_s.is_some_and(|s| s < 60),
                "seed {seed}: {out:?}"
            );
            assert!(out.compared > 500, "seed {seed}: {} compared", out.compared);
            assert!(
                out.violations.is_empty(),
                "seed {seed}: spreads beyond the tolerance {:?}",
                out.violations
            );
            assert!(
                out.max_spread_us < 10_000,
                "seed {seed}: {}",
                out.max_spread_us
            );
            // Every server is aligned at the end (the windows are wide enough for every lag).
            assert!(
                out.states.iter().all(|s| *s == AlignState::Aligned),
                "seed {seed}: {:?}",
                out.states
            );
            // The controller change moved nothing: the members keep their plans while the new
            // decider learns the clocks, and the plan it adopts sends as before (within the
            // drift of the clocks until it measured the rate of the source again).
            let mut handover_us = 0;
            for (before, early, late) in &out.handovers {
                for ((b, e), l) in before.iter().zip(early).zip(late) {
                    assert!(close(*e, *b, 2_000), "seed {seed}: delay {b} -> {e}");
                    assert!(close(*l, *b, 5_000), "seed {seed}: delay {b} -> {l}");
                    handover_us = handover_us.max((l - b).abs());
                }
            }
            assert_eq!(out.handovers.len(), 1);
            let at = |s: i64| out.targets.iter().find(|(t, _)| *t == s).unwrap().1;
            assert!(
                close(at(699), at(700 + HANDOVER_LATE_S), 5_000),
                "seed {seed}: the target moved over the controller change"
            );
            // Moves are at least the guard period apart.
            for w in out.moves.windows(2) {
                assert!(w[1] - w[0] >= GUARD_US / S, "seed {seed}: {:?}", out.moves);
            }
            eprintln!(
                "seed {seed}, {n} servers: first plan at {:?} s, {} keyframes compared, worst spread {} us, handover {} us, moves {:?}",
                out.first_plan_s, out.compared, out.max_spread_us, handover_us, out.moves
            );
        }
    }

    #[test]
    fn the_slowest_server_leaving_and_returning_moves_nothing() {
        let mut rng = Rng::new(5);
        let nodes = vec![
            spec(&mut rng, 0.0, 2.0, 30.0),
            spec(&mut rng, 4.0, 2.0, 30.0),
            spec(&mut rng, 9.0, 2.0, 30.0),
        ];
        let mut sc = Scenario::new(5, nodes, 900);
        sc.events = vec![(200, Event::Down(2)), (500, Event::Up(2))];
        let out = run(&sc);
        assert!(out.moves.is_empty(), "{:?}", out.moves);
        let first = out.targets.first().unwrap().1;
        // The target shown follows the measured lag of the earliest server (arrival jitter
        // and clock errors of a few milliseconds); the plan itself does not move.
        let off: Vec<_> = out
            .targets
            .iter()
            .filter(|(_, t)| !close(*t, first, 5_000))
            .take(8)
            .collect();
        assert!(
            off.is_empty(),
            "first {first}: {off:?} of {}",
            out.targets.len()
        );
        assert!(close(first, 11 * S, 20_000), "{first}");
        assert!(out.violations.is_empty(), "{:?}", out.violations);
        assert!(out.states.iter().all(|s| *s == AlignState::Aligned));
        assert!(close(out.delays[0], 11 * S, 20_000));
        assert!(close(out.delays[2], 2 * S, 20_000));
    }

    #[test]
    fn a_server_that_stays_behind_raises_the_target_once_after_the_guard() {
        let mut rng = Rng::new(9);
        let nodes = vec![
            spec(&mut rng, 0.0, 2.0, 30.0),
            spec(&mut rng, 5.0, 2.0, 30.0),
            spec(&mut rng, 20.0, 2.0, 30.0),
        ];
        let mut sc = Scenario::new(9, nodes, 1600);
        // The slow server is off when the first plan is made, and comes later.
        sc.events = vec![(0, Event::Down(2)), (100, Event::Up(2))];
        let out = run(&sc);
        let first = out.targets.first().unwrap().1;
        assert!(close(first, 7 * S, 20_000), "{first}");
        assert_eq!(out.moves.len(), 1, "{:?}", out.moves);
        let first_plan = out.first_plan_s.unwrap();
        assert!(out.moves[0] >= first_plan + GUARD_US / S, "{:?}", out.moves);
        let last = out.targets.last().unwrap().1;
        assert!(close(last, 22 * S, 20_000), "{last}");
        assert!(close(out.delays[0], 22 * S, 20_000), "{:?}", out.delays);
        assert!(close(out.delays[1], 17 * S, 20_000), "{:?}", out.delays);
        assert!(close(out.delays[2], 2 * S, 20_000), "{:?}", out.delays);
        assert!(out.violations.is_empty(), "{:?}", out.violations);
    }

    #[test]
    fn a_rise_never_pushes_a_fitting_server_beyond_its_maximum() {
        let mut rng = Rng::new(11);
        let nodes = vec![
            spec(&mut rng, 0.0, 2.0, 15.0),
            spec(&mut rng, 5.0, 2.0, 30.0),
            spec(&mut rng, 25.0, 2.0, 30.0),
            spec(&mut rng, 26.0, 2.0, 30.0),
        ];
        let mut sc = Scenario::new(11, nodes, 1500);
        sc.events = vec![
            (0, Event::Down(2)),
            (0, Event::Down(3)),
            (100, Event::Up(2)),
            (100, Event::Up(3)),
        ];
        let out = run(&sc);
        // Two servers behind would fit at 28 s, but the first server holds at most 15 s: the
        // target stays where every server that fits now keeps fitting.
        assert!(out.moves.is_empty(), "{:?}", out.moves);
        assert!(out.delays[0] <= 15 * S);
    }

    #[test]
    fn a_request_moves_the_target_at_once_on_every_server() {
        let mut rng = Rng::new(13);
        let nodes = vec![
            spec(&mut rng, 0.0, 2.0, 30.0),
            spec(&mut rng, 5.0, 2.0, 30.0),
            spec(&mut rng, 20.0, 2.0, 30.0),
        ];
        let mut sc = Scenario::new(13, nodes, 400);
        sc.events = vec![
            (0, Event::Down(2)),
            (100, Event::Up(2)),
            (300, Event::Request(Request::Fit)),
        ];
        let out = run(&sc);
        // Before the guard period is over: only the request moves the target (no waiting),
        // coordinated on every server.
        assert_eq!(out.moves, vec![300], "{:?}", out.moves);
        assert!(close(out.targets.last().unwrap().1, 22 * S, 20_000));
        assert!(out.violations.is_empty(), "{:?}", out.violations);
        assert!(out.states.iter().all(|s| *s == AlignState::Aligned));
    }

    #[test]
    fn manual_retarget_waits_for_a_request() {
        let mut rng = Rng::new(19);
        let nodes = vec![
            spec(&mut rng, 0.0, 2.0, 30.0),
            spec(&mut rng, 5.0, 2.0, 30.0),
            spec(&mut rng, 20.0, 2.0, 30.0),
        ];
        let mut sc = Scenario::new(19, nodes, 1500);
        sc.manual = true;
        sc.events = vec![
            (0, Event::Down(2)),
            (100, Event::Up(2)),
            (1300, Event::Request(Request::Fit)),
        ];
        let out = run(&sc);
        // The slow server stays behind long past the guard period until the operator asks.
        assert_eq!(out.moves, vec![1300], "{:?}", out.moves);
        let before = out.targets.iter().find(|(t, _)| *t == 1299).unwrap().1;
        assert!(close(before, 7 * S, 20_000), "{before}");
        assert!(close(out.targets.last().unwrap().1, 22 * S, 20_000));
        assert!(out.states.iter().all(|s| *s == AlignState::Aligned));
    }

    #[test]
    fn tighten_lowers_the_target_and_nothing_lowers_it_by_itself() {
        let mut rng = Rng::new(23);
        let nodes = vec![
            spec(&mut rng, 0.0, 2.0, 30.0),
            spec(&mut rng, 5.0, 2.0, 30.0),
            spec(&mut rng, 20.0, 2.0, 30.0),
        ];
        let mut sc = Scenario::new(23, nodes, 1400);
        // The slow server is in the first plan (22 s), leaves for good: the target stays.
        sc.events = vec![
            (200, Event::Down(2)),
            (1200, Event::Request(Request::Tighten)),
        ];
        let out = run(&sc);
        let before = out.targets.iter().find(|(t, _)| *t == 1199).unwrap().1;
        assert!(close(before, 22 * S, 20_000), "{before}");
        // Tighten takes the servers that are there: 5 s + 2 s.
        assert_eq!(out.moves, vec![1200], "{:?}", out.moves);
        assert!(close(out.targets.last().unwrap().1, 7 * S, 20_000));
        assert!(close(out.delays[0], 7 * S, 20_000), "{:?}", out.delays);
        assert!(close(out.delays[1], 2 * S, 20_000), "{:?}", out.delays);
        assert!(out.violations.is_empty(), "{:?}", out.violations);
    }

    #[test]
    fn a_server_fed_by_another_member_is_left_out() {
        let mut rng = Rng::new(17);
        let nodes = vec![
            spec(&mut rng, 0.0, 2.0, 30.0),
            spec(&mut rng, 6.0, 2.0, 30.0),
            spec(&mut rng, 8.0, 2.0, 30.0),
        ];
        let mut sc = Scenario::new(17, nodes, 300);
        sc.events = vec![(150, Event::Fed(2, true))];
        let out = run(&sc);
        assert_eq!(out.states[2], AlignState::FedByMember);
        assert_eq!(out.delays[2], 2 * S);
        assert_eq!(out.states[0], AlignState::Aligned);
        assert!(out.moves.is_empty());
    }

    /// A PTS offset near half the 33-bit space: the shift is taken the short way around the
    /// wrap.
    const RESTAMP: i64 = (1 << 32) + 12_345;

    fn three(seed: u64) -> Vec<NodeSpec> {
        let mut rng = Rng::new(seed);
        vec![
            spec(&mut rng, 0.0, 2.0, 30.0),
            spec(&mut rng, 4.0, 2.0, 30.0),
            spec(&mut rng, 9.0, 2.0, 30.0),
        ]
    }

    #[test]
    fn a_server_behind_a_restamping_hop_aligns_with_the_others() {
        let mut nodes = three(31);
        nodes[1].pts_offset = RESTAMP;
        let mut sc = Scenario::new(31, nodes, 600);
        // The hop restarts with another offset: the server is matched again.
        sc.events = vec![(300, Event::Restamp(1, -77_777_777))];
        let out = run(&sc);
        assert!(out.first_plan_s.is_some_and(|s| s < 40), "{out:?}");
        assert!(
            out.states.iter().all(|s| *s == AlignState::Aligned),
            "{:?}",
            out.states
        );
        assert!(close(out.delays[0], 11 * S, 20_000), "{:?}", out.delays);
        assert!(close(out.delays[1], 7 * S, 20_000), "{:?}", out.delays);
        assert!(close(out.delays[2], 2 * S, 20_000), "{:?}", out.delays);
        assert!(out.moves.is_empty(), "{:?}", out.moves);
        assert!(out.violations.is_empty(), "{:?}", out.violations);
        assert!(out.max_spread_us < 10_000, "{}", out.max_spread_us);
        eprintln!(
            "restamped: {} keyframes compared, worst spread {} us",
            out.compared, out.max_spread_us
        );
    }

    #[test]
    fn the_first_plan_waits_for_a_restamped_slowest_server() {
        let mut nodes = three(53);
        nodes[2].pts_offset = RESTAMP;
        let out = run(&Scenario::new(53, nodes, 200));
        let first = out.targets.first().unwrap().1;
        assert!(close(first, 11 * S, 20_000), "{first}");
        assert!(out.moves.is_empty(), "{:?}", out.moves);
        assert!(
            out.states.iter().all(|s| *s == AlignState::Aligned),
            "{:?}",
            out.states
        );
    }

    #[test]
    fn restamped_servers_stay_aligned_through_everything() {
        for seed in 0..8u64 {
            let n = 3 + usize::try_from(seed % 4).unwrap();
            let mut sc = eventful(seed, n);
            sc.nodes[1].pts_offset = RESTAMP;
            sc.nodes[n - 1].pts_offset = -(1 << 30);
            let out = run(&sc);
            assert!(
                out.violations.is_empty(),
                "seed {seed}: {:?}",
                out.violations
            );
            assert!(
                out.max_spread_us < 10_000,
                "seed {seed}: {}",
                out.max_spread_us
            );
            assert!(
                out.states.iter().all(|s| *s == AlignState::Aligned),
                "seed {seed}: {:?}",
                out.states
            );
            for (before, early, late) in &out.handovers {
                for ((b, e), l) in before.iter().zip(early).zip(late) {
                    assert!(close(*e, *b, 2_000), "seed {seed}: delay {b} -> {e}");
                    assert!(close(*l, *b, 5_000), "seed {seed}: delay {b} -> {l}");
                }
            }
        }
    }

    #[test]
    fn another_encode_stays_a_different_source() {
        let mut nodes = three(37);
        nodes[2].encode = 7;
        nodes[2].pts_offset = RESTAMP;
        let out = run(&Scenario::new(37, nodes, 300));
        assert_eq!(out.states[0], AlignState::Aligned);
        assert_eq!(out.states[1], AlignState::Aligned);
        assert_eq!(out.states[2], AlignState::DifferentSource);
        assert!(close(out.targets.last().unwrap().1, 6 * S, 20_000));
    }

    #[test]
    fn a_server_without_shifts_is_never_given_one() {
        // Two servers of a version without shifts on different timestamps: the plan can be on
        // the timestamps of only one, the other stays out (as before stage 3a)...
        let mut nodes = three(41);
        nodes[0].legacy = true;
        nodes[1].pts_offset = RESTAMP;
        nodes[1].legacy = true;
        let out = run(&Scenario::new(41, nodes, 300));
        assert_eq!(
            out.states[1],
            AlignState::DifferentSource,
            "{:?}",
            out.states
        );
        assert_eq!(out.states[0], AlignState::Aligned);
        assert_eq!(out.states[2], AlignState::Aligned);
        assert!(out.violations.is_empty(), "{:?}", out.violations);
        // ... and a single one keeps its timestamps: the plan is on them and the others shift
        // (once with the old server on the original timestamps, once behind the hop).
        let mut nodes = three(43);
        nodes[0].legacy = true;
        nodes[1].pts_offset = RESTAMP;
        nodes[2].pts_offset = RESTAMP;
        let out = run(&Scenario::new(43, nodes, 300));
        assert!(
            out.states.iter().all(|s| *s == AlignState::Aligned),
            "{:?}",
            out.states
        );
        assert!(out.violations.is_empty(), "{:?}", out.violations);
        let mut nodes = three(47);
        nodes[1].pts_offset = RESTAMP;
        nodes[1].legacy = true;
        let out = run(&Scenario::new(47, nodes, 300));
        assert!(
            out.states.iter().all(|s| *s == AlignState::Aligned),
            "{:?}",
            out.states
        );
        assert!(out.violations.is_empty(), "{:?}", out.violations);
        assert!(out.max_spread_us < 10_000, "{}", out.max_spread_us);
    }
}
