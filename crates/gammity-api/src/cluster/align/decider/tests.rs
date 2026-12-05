//! Unit and property tests of the decider.

use proptest::prelude::*;

use super::*;
use crate::cluster::align::plan::{Applied, Policy};
use crate::cluster::align_sim::{Event, Rng, Scenario, run, spec};

const S: i64 = US_PER_S;
const KEY: &str = "k";

/// A source that sends a keyframe every second; content `c` (microseconds) has this PTS.
fn pts_of(c: i64) -> u64 {
    u64::try_from(c / 1000 * 90).unwrap() + 1_000_000
}

/// One member of a synthetic channel: lag, floor and max (seconds), digest seed.
#[derive(Clone)]
struct Fake {
    node: &'static str,
    lag: i64,
    floor: i64,
    max: i64,
    timeline: u64,
    applied: Option<Applied>,
    drift_err: i64,
    fed: bool,
    /// What it samples (keyframes, or the PCR grid of a channel without clear video).
    kind: SampleKind,
    /// When its server started (decider clock): it reports what arrived from then on, so a
    /// lagging member whose input was already flowing has content the others never saw.
    /// `None`: it reports content from the start of the source on.
    from: Option<i64>,
    /// Added to its PTS: the same encode restamped on the way (stage 3a).
    pts_offset: i64,
    /// Every keyframe has the same digest (a picture that does not change).
    still: bool,
    /// Its pictures repeat every this many keyframes (a loop); 0: they never do.
    period: u64,
    /// It applies PTS shifts.
    shifts: bool,
}

impl Fake {
    /// The PTS of content `c` on its timeline (a jump puts the content elsewhere).
    fn pts(&self, c: i64) -> u64 {
        gammity_core::align::schedule::pts_add(
            pts_of(c),
            (self.timeline as i64 - 1) * 3_000_000_000 + self.pts_offset,
        )
    }

    fn new(node: &'static str, lag_s: i64, floor_s: i64, max_s: i64) -> Self {
        Self {
            node,
            lag: lag_s * S,
            floor: floor_s * S,
            max: max_s * S,
            timeline: 1,
            applied: None,
            drift_err: 0,
            fed: false,
            kind: SampleKind::Keyframe,
            from: None,
            pts_offset: 0,
            still: false,
            period: 0,
            shifts: true,
        }
    }

    /// Its facts at `now` (decider clock): the last six keyframes it received.
    fn facts(&self, now: i64) -> MemberFacts {
        let newest = (now - self.lag).div_euclid(S);
        let samples = (newest - 5..=newest)
            .filter(|k| match self.from {
                Some(from) => k * S + self.lag >= from,
                None => *k >= 0,
            })
            .map(|k| Sample {
                kind: self.kind,
                pts: self.pts(k * S),
                digest: if self.still {
                    7
                } else if self.period > 0 {
                    k as u64 % self.period
                } else {
                    k as u64
                }
                .wrapping_mul(31)
                    ^ (self.timeline << 40),
                arrival_us: k * S + self.lag,
            })
            .collect();
        MemberFacts {
            node: self.node.to_owned(),
            key: KEY.to_owned(),
            stream: KEY.to_owned(),
            state: AlignState::Aligned,
            input: Some("a".to_owned()),
            fed_from: if self.fed {
                vec!["n0".to_owned()]
            } else {
                Vec::new()
            },
            samples,
            error_us: Some(0),
            floor_us: self.floor,
            max_us: self.max,
            applied: self.applied,
            policy: Policy::default(),
            clock_drift_err_ppb: self.drift_err,
            applies_pts_shift: self.shifts,
            ..MemberFacts::default()
        }
    }
}

fn step(d: &mut Decider, now: i64, fakes: &[Fake]) -> BTreeMap<String, Plan> {
    let facts: Vec<MemberFacts> = fakes.iter().map(|f| f.facts(now)).collect();
    d.step(now, &facts).into_iter().collect()
}

/// Runs `fakes` from `from` to `to` (seconds), one step a second; the last plans.
fn steps(d: &mut Decider, from: i64, to: i64, fakes: &[Fake]) -> BTreeMap<String, Plan> {
    let mut last = BTreeMap::new();
    for s in from..to {
        last = step(d, s * S, fakes);
    }
    last
}

/// The delay a plan asks of a member: its send moment of the newest content minus arrival.
fn delay_of(plan: &Plan, fake: &Fake, now: i64) -> i64 {
    let c = (now - fake.lag).div_euclid(S) * S;
    let pts = gammity_core::align::schedule::pts_add(fake.pts(c), plan.pts_shift);
    plan.anchor.unwrap().time_of(pts) - (c + fake.lag)
}

fn close(a: i64, b: i64, within: i64) -> bool {
    (a - b).abs() <= within
}

#[test]
fn the_first_plan_takes_the_smallest_target_in_the_most_intervals() {
    let fakes = [
        Fake::new("n0", 0, 3, 35),
        Fake::new("n1", 12, 3, 35),
        Fake::new("n2", 30, 3, 35),
    ];
    let mut d = Decider::new();
    let plans = steps(&mut d, 0, 60, &fakes);
    let (target, generation) = d.target(KEY).unwrap();
    assert!(close(target, 33 * S, 1_000), "{target}");
    assert_eq!(generation, 1);
    for (f, want) in fakes.iter().zip([33, 21, 3]) {
        let p = &plans[f.node];
        assert_eq!(p.state, AlignState::Aligned, "{p:?}");
        assert!(close(delay_of(p, f, 59 * S), want * S, 1_000));
    }
}

#[test]
fn a_lagging_member_whose_input_was_already_flowing_is_in_the_first_plan() {
    // The three servers start at 20 s with their inputs already flowing (relays that delay
    // one source by 0, 4 and 9 s). The slowest first reports content the fastest never saw:
    // it has enough keyframes to be matched long before they overlap the fastest's.
    let mut fakes = [
        Fake::new("n0", 0, 2, 30),
        Fake::new("n1", 4, 2, 30),
        Fake::new("n2", 9, 2, 30),
    ];
    for f in &mut fakes {
        f.from = Some(20 * S);
    }
    let mut d = Decider::new();
    let plans = steps(&mut d, 20, 80, &fakes);
    let (target, generation) = d.target(KEY).unwrap();
    // 9 s + 2 s: the slowest member is in.
    assert!(close(target, 11 * S, 1_000), "{target}");
    assert_eq!(generation, 1);
    for f in &fakes {
        assert_eq!(
            plans[f.node].state,
            AlignState::Aligned,
            "{:?}",
            plans[f.node]
        );
    }
}

#[test]
fn a_member_that_misses_an_exchange_before_the_first_plan_is_still_in_it() {
    let fakes = [
        Fake::new("n0", 0, 2, 30),
        Fake::new("n1", 4, 2, 30),
        Fake::new("n2", 9, 2, 30),
    ];
    let mut d = Decider::new();
    steps(&mut d, 0, 7, &fakes);
    // The slowest does not answer while the other two match (a busy server).
    steps(&mut d, 7, 13, &fakes[..2]);
    let plans = steps(&mut d, 13, 70, &fakes);
    let (target, generation) = d.target(KEY).unwrap();
    assert!(close(target, 11 * S, 1_000), "{target}");
    assert_eq!(generation, 1);
    for f in &fakes {
        assert_eq!(
            plans[f.node].state,
            AlignState::Aligned,
            "{:?}",
            plans[f.node]
        );
    }
}

#[test]
fn a_member_on_another_timeline_is_a_different_source() {
    let mut other = Fake::new("n2", 4, 2, 30);
    other.timeline = 2;
    let fakes = [Fake::new("n0", 0, 2, 30), Fake::new("n1", 3, 2, 30), other];
    let mut d = Decider::new();
    let plans = steps(&mut d, 0, 60, &fakes);
    assert_eq!(plans["n0"].state, AlignState::Aligned);
    assert_eq!(plans["n2"].state, AlignState::DifferentSource);
    assert_eq!(plans["n2"].reason, Some(AlignReason::TimelineJump));
    // The plan is made for the two that match: 3 s + 2 s.
    assert!(close(d.target(KEY).unwrap().0, 5 * S, 1_000));
}

#[test]
fn a_member_fed_by_another_gets_no_anchor() {
    let mut fed = Fake::new("n2", 1, 2, 30);
    fed.fed = true;
    let fakes = [Fake::new("n0", 0, 2, 30), Fake::new("n1", 3, 2, 30), fed];
    let mut d = Decider::new();
    let plans = steps(&mut d, 0, 60, &fakes);
    assert!(plans["n0"].anchor.is_some());
    assert!(plans["n2"].anchor.is_none());
    assert_eq!(plans["n2"].state, AlignState::FedByMember);
}

#[test]
fn a_new_decider_adopts_the_plan_the_members_apply() {
    let mut fakes = vec![
        Fake::new("n0", 0, 2, 30),
        Fake::new("n1", 6, 2, 30),
        Fake::new("n2", 9, 2, 30),
    ];
    let mut old = Decider::new();
    let plans = steps(&mut old, 0, 100, &fakes);
    let (target, generation) = old.target(KEY).unwrap();
    for f in &mut fakes {
        let p = &plans[f.node];
        f.applied = Some(Applied {
            generation: p.generation,
            anchor: p.anchor.unwrap(),
            next: None,
            pts_shift: 0,
        });
    }
    let mut new = Decider::new();
    let plans = steps(&mut new, 100, 110, &fakes);
    let (t, g) = new.target(KEY).unwrap();
    assert_eq!(g, generation);
    assert!(close(t, target, 1_000), "{t} vs {target}");
    for f in &fakes {
        let before = delay_of(&old_plan(f, &fakes, 100), f, 109 * S);
        assert!(close(delay_of(&plans[f.node], f, 109 * S), before, 1_000));
    }
    // A new plan of the new decider carries a higher generation than any it has seen: the
    // slowest server leaves and the operator tightens.
    new.request(KEY, Request::Tighten);
    steps(&mut new, 110, 112, &fakes[..2]);
    assert!(new.target(KEY).unwrap().1 > generation);
}

/// The plan the members applied (their `applied` anchor, as a plan).
fn old_plan(f: &Fake, _all: &[Fake], _at: i64) -> Plan {
    let a = f.applied.unwrap();
    Plan {
        key: KEY.to_owned(),
        generation: a.generation,
        anchor: Some(a.anchor),
        next: None,
        pts_shift: 0,
        state: AlignState::Aligned,
        reason: None,
        reason_ms: None,
        target_us: None,
        members: Vec::new(),
    }
}

/// What a node persists of a plan it received.
fn restored_of(plan: &Plan) -> Restored {
    Restored {
        generation: plan.generation,
        target_us: plan.target_us,
        members: plan
            .members
            .iter()
            .filter_map(|m| {
                Some(RestoredMember {
                    node: m.node.clone(),
                    lag_us: m.lag_us?,
                    floor_us: m.floor_us?,
                    max_us: m.max_us?,
                })
            })
            .collect(),
    }
}

#[test]
fn a_restored_table_brings_an_absent_member_back_with_its_lag() {
    let mut fakes = vec![
        Fake::new("n0", 0, 2, 30),
        Fake::new("n1", 6, 2, 30),
        Fake::new("n2", 9, 2, 30),
    ];
    let mut old = Decider::new();
    let plans = steps(&mut old, 0, 100, &fakes);
    let table = restored_of(&plans["n0"]);
    assert_eq!(table.members.len(), 3);
    for f in &mut fakes {
        let p = &plans[f.node];
        f.applied = Some(Applied {
            generation: p.generation,
            anchor: p.anchor.unwrap(),
            next: None,
            pts_shift: 0,
        });
    }
    // The slowest member is away when the new decider starts: it knows it from the table.
    let mut new = Decider::new();
    new.restore(KEY, table);
    let plans = steps(&mut new, 100, 110, &fakes[..2]);
    let row = plans["n0"].members.iter().find(|m| m.node == "n2").unwrap();
    assert!(!row.present);
    assert!(close(row.lag_us.unwrap(), 9 * S, 1_000), "{row:?}");
    assert_eq!(row.max_us, Some(30 * S));
    // The target is the earlier one, in the frame of the earliest member, absent or not.
    assert!(close(
        new.target(KEY).unwrap().0,
        old.target(KEY).unwrap().0,
        1_000
    ));
    // The member that comes back is not a new member: the target does not move.
    let target = new.target(KEY).unwrap();
    steps(&mut new, 110, 130, &fakes);
    assert_eq!(new.target(KEY), Some(target));
    assert_eq!(new.retargets(KEY), 0);
}

#[test]
fn a_first_plan_keeps_the_restored_target_when_it_fits_as_many_members() {
    let fakes = [
        Fake::new("n0", 0, 3, 35),
        Fake::new("n1", 12, 3, 35),
        Fake::new("n2", 30, 3, 35),
    ];
    let mut old = Decider::new();
    let plans = steps(&mut old, 0, 60, &fakes);
    let table = restored_of(&plans["n0"]);
    assert!(close(old.target(KEY).unwrap().0, 33 * S, 1_000));
    // Without the table the two that are there would settle on 15 s; with it, the 33 s that
    // fits both just as well.
    let mut plain = Decider::new();
    steps(&mut plain, 0, 60, &fakes[..2]);
    assert!(close(plain.target(KEY).unwrap().0, 15 * S, 1_000));
    let mut restored = Decider::new();
    restored.restore(KEY, table);
    steps(&mut restored, 0, 60, &fakes[..2]);
    assert!(close(restored.target(KEY).unwrap().0, 33 * S, 1_000));
    // The generation goes on from the earlier decider's.
    assert!(restored.target(KEY).unwrap().1 > old.target(KEY).unwrap().1);
}

#[test]
fn a_restored_target_that_fits_fewer_members_is_not_kept() {
    let fakes = [Fake::new("n0", 0, 3, 35), Fake::new("n1", 12, 3, 35)];
    let mut old = Decider::new();
    let plans = steps(&mut old, 0, 60, &fakes);
    let mut table = restored_of(&plans["n0"]);
    // A table from a time when the target was far above what fits n0.
    table.target_us = Some(50 * S);
    let mut d = Decider::new();
    d.restore(KEY, table);
    steps(&mut d, 0, 60, &fakes);
    assert!(close(d.target(KEY).unwrap().0, 15 * S, 1_000));
}

#[test]
fn a_takeover_waits_for_the_clocks_and_sends_nothing_meanwhile() {
    let mut fakes = vec![Fake::new("n0", 0, 2, 30), Fake::new("n1", 6, 2, 30)];
    let mut old = Decider::new();
    let plans = steps(&mut old, 0, 100, &fakes);
    for f in &mut fakes {
        let p = &plans[f.node];
        f.applied = Some(Applied {
            generation: p.generation,
            anchor: p.anchor.unwrap(),
            next: None,
            pts_shift: 0,
        });
        f.drift_err = ADOPT_DRIFT_PPB * 10;
    }
    let mut new = Decider::new();
    for s in 100..100 + ADOPT_WAIT_US / S {
        assert!(step(&mut new, s * S, &fakes).is_empty(), "at {s} s");
        assert!(new.target(KEY).is_none());
    }
    // After the wait it adopts with the best clock it has.
    let plans = step(&mut new, (100 + ADOPT_WAIT_US / S) * S, &fakes);
    assert_eq!(plans.len(), 2);
    assert_eq!(new.target(KEY).unwrap().1, old.target(KEY).unwrap().1);
    // With a known drift it adopts at once.
    for f in &mut fakes {
        f.drift_err = ADOPT_DRIFT_PPB / 2;
    }
    let mut quick = Decider::new();
    assert_eq!(step(&mut quick, 100 * S, &fakes).len(), 2);
}

#[test]
fn a_request_is_coordinated_from_a_picture_sent_later() {
    let fakes = [
        Fake::new("n0", 0, 2, 30),
        Fake::new("n1", 5, 2, 30),
        Fake::new("n2", 20, 2, 30),
    ];
    let mut d = Decider::new();
    // n2 is not there for the first plan: 5 s + 2 s.
    let mut plans = steps(&mut d, 0, 60, &fakes[..2]);
    assert!(close(d.target(KEY).unwrap().0, 7 * S, 1_000));
    plans.extend(steps(&mut d, 60, 100, &fakes));
    assert_eq!(plans["n2"].state, AlignState::Behind);
    assert_eq!(plans["n2"].reason, Some(AlignReason::TooFarBehind));
    let generation = d.target(KEY).unwrap().1;
    d.request(KEY, Request::Fit);
    let plans = step(&mut d, 100 * S, &fakes);
    let p = &plans["n0"];
    let (from, next) = p.next.unwrap();
    let anchor = p.anchor.unwrap();
    // The change holds from the picture the group sends LEAD_US from now.
    assert!(close(anchor.time_of(from), 100 * S + LEAD_US, 2_000));
    assert!(close(
        next.time_of(from) - anchor.time_of(from),
        15 * S,
        2_000
    ));
    assert!(p.generation > generation);
    // Every member gets the same change.
    for f in &fakes {
        assert_eq!(plans[f.node].next.map(|n| n.0), Some(from));
    }
    // Once in force (the picture is sent 15 s later than it would have been) it is folded
    // into the plan.
    steps(&mut d, 101, 125, &fakes);
    let plans = step(&mut d, 125 * S, &fakes);
    assert!(plans["n0"].next.is_none());
    assert!(close(d.target(KEY).unwrap().0, 22 * S, 1_000));
    assert_eq!(plans["n2"].state, AlignState::Aligned);
}

#[test]
fn a_move_of_the_target_is_an_event_with_the_old_and_new_target_and_who_asked() {
    let fakes = [
        Fake::new("n0", 0, 2, 30),
        Fake::new("n1", 5, 2, 30),
        Fake::new("n2", 20, 2, 30),
    ];
    let mut d = Decider::new();
    steps(&mut d, 0, 60, &fakes[..2]);
    steps(&mut d, 60, 100, &fakes);
    assert!(d.take_events().is_empty(), "no move yet");
    d.request_by(KEY, Request::Fit, "alice");
    step(&mut d, 100 * S, &fakes);
    let events = d.take_events();
    assert_eq!(events.len(), 1, "{events:?}");
    let e = &events[0];
    assert_eq!(e.key, KEY);
    assert_eq!(e.by, "alice");
    assert!(close(e.from_us, 7 * S, 1_000), "{e:?}");
    assert!(close(e.to_us, 22 * S, 1_000), "{e:?}");
    assert!(d.take_events().is_empty(), "taken once");
    // A request without a name is the operator's, not the automatic rise.
    d.request(KEY, Request::Tighten);
    steps(&mut d, 101, 130, &fakes);
    for e in d.take_events() {
        assert_eq!(e.by, "operator");
    }
}

#[test]
fn the_base_follows_a_timeline_jump_and_keeps_every_delay() {
    let mut fakes = vec![Fake::new("n0", 0, 2, 30), Fake::new("n1", 4, 2, 30)];
    let mut d = Decider::new();
    let before = steps(&mut d, 0, 80, &fakes);
    let delays: Vec<i64> = fakes
        .iter()
        .map(|f| delay_of(&before[f.node], f, 79 * S))
        .collect();
    let (target, generation) = d.target(KEY).unwrap();
    // The source jumps: new digests, and the PTS of content goes elsewhere.
    for f in &mut fakes {
        f.timeline = 2;
    }
    let after = steps(&mut d, 80, 100, &fakes);
    let (t, g) = d.target(KEY).unwrap();
    assert!(g > generation);
    assert!(close(t, target, 1_000));
    for (f, before) in fakes.iter().zip(delays) {
        assert_eq!(after[f.node].state, AlignState::Aligned);
        assert!(close(delay_of(&after[f.node], f, 99 * S), before, 1_000));
    }
}

#[test]
fn members_sampled_on_the_pcr_grid_are_matched_and_aligned() {
    let mut fakes = vec![
        Fake::new("n0", 0, 2, 30),
        Fake::new("n1", 4, 2, 30),
        Fake::new("n2", 9, 2, 30),
    ];
    for f in &mut fakes {
        f.kind = SampleKind::Pcr;
    }
    let mut d = Decider::new();
    let plans = steps(&mut d, 0, 60, &fakes);
    assert!(close(d.target(KEY).unwrap().0, 11 * S, 1_000));
    for (f, want) in fakes.iter().zip([11, 7, 2]) {
        let p = &plans[f.node];
        assert_eq!(p.state, AlignState::Aligned, "{p:?}");
        assert!(close(delay_of(p, f, 59 * S), want * S, 1_000));
    }
}

#[test]
fn samples_of_another_kind_never_match_even_with_the_same_pts_and_digest() {
    // n2 reports exactly the PTS and digests of the others, but as PCR samples.
    let mut other = Fake::new("n2", 4, 2, 30);
    other.kind = SampleKind::Pcr;
    let fakes = [Fake::new("n0", 0, 2, 30), Fake::new("n1", 3, 2, 30), other];
    let mut d = Decider::new();
    let plans = steps(&mut d, 0, 60, &fakes);
    assert_eq!(plans["n0"].state, AlignState::Aligned);
    assert_eq!(plans["n1"].state, AlignState::Aligned);
    assert_eq!(plans["n2"].state, AlignState::DifferentSource);
    assert!(close(d.target(KEY).unwrap().0, 5 * S, 1_000));
}

#[test]
fn a_change_of_sample_kind_is_a_new_timeline_that_keeps_every_delay() {
    // Scrambling ends: the members go from the PCR grid to keyframes (here with the same
    // numbers, which must not keep the old plan).
    let mut fakes = vec![Fake::new("n0", 0, 2, 30), Fake::new("n1", 4, 2, 30)];
    for f in &mut fakes {
        f.kind = SampleKind::Pcr;
    }
    let mut d = Decider::new();
    let before = steps(&mut d, 0, 80, &fakes);
    let delays: Vec<i64> = fakes
        .iter()
        .map(|f| delay_of(&before[f.node], f, 79 * S))
        .collect();
    let (target, generation) = d.target(KEY).unwrap();
    for f in &mut fakes {
        f.kind = SampleKind::Keyframe;
    }
    let after = steps(&mut d, 80, 100, &fakes);
    let (t, g) = d.target(KEY).unwrap();
    assert!(g > generation);
    assert!(close(t, target, 1_000));
    for (f, before) in fakes.iter().zip(delays) {
        assert_eq!(after[f.node].state, AlignState::Aligned);
        assert!(close(delay_of(&after[f.node], f, 99 * S), before, 1_000));
    }
}

/// Near half the 33-bit space: the shift is taken the short way around the wrap.
const RESTAMP: i64 = (1 << 32) + 4_321;

fn same_pts_shift(a: i64, b: i64) -> bool {
    gammity_core::align::schedule::pts_add(0, a) == gammity_core::align::schedule::pts_add(0, b)
}

#[test]
fn a_restamped_member_is_matched_on_its_digests_and_given_its_shift() {
    let mut hop = Fake::new("n1", 4, 2, 30);
    hop.pts_offset = RESTAMP;
    let fakes = [Fake::new("n0", 0, 2, 30), hop, Fake::new("n2", 9, 2, 30)];
    let mut d = Decider::new();
    let plans = steps(&mut d, 0, 60, &fakes);
    assert!(close(d.target(KEY).unwrap().0, 11 * S, 1_000));
    assert_eq!(plans["n0"].pts_shift, 0);
    assert_eq!(plans["n2"].pts_shift, 0);
    assert!(
        same_pts_shift(plans["n1"].pts_shift, -RESTAMP),
        "{}",
        plans["n1"].pts_shift
    );
    for (f, want) in fakes.iter().zip([11, 7, 2]) {
        let p = &plans[f.node];
        assert_eq!(p.state, AlignState::Aligned, "{p:?}");
        assert!(close(delay_of(p, f, 59 * S), want * S, 1_000));
    }
}

#[test]
fn a_picture_that_does_not_change_is_no_match_on_its_digests_alone() {
    // Every keyframe has the same digest: any PTS difference fits, so none is taken.
    let mut fakes = vec![Fake::new("n0", 0, 2, 30), Fake::new("n1", 4, 2, 30)];
    fakes[1].pts_offset = RESTAMP;
    for f in &mut fakes {
        f.still = true;
    }
    let mut d = Decider::new();
    let plans = steps(&mut d, 0, 60, &fakes);
    assert!(d.target(KEY).is_none());
    assert_ne!(plans["n1"].state, AlignState::Aligned);
    // With equal PTS the same still picture matches (stage 1).
    fakes[1].pts_offset = 0;
    let mut d = Decider::new();
    let plans = steps(&mut d, 0, 60, &fakes);
    assert_eq!(plans["n1"].state, AlignState::Aligned);
}

#[test]
fn a_shift_found_before_the_picture_stood_still_is_kept() {
    let mut fakes = vec![Fake::new("n0", 0, 2, 30), Fake::new("n1", 4, 2, 30)];
    fakes[1].pts_offset = RESTAMP;
    let mut d = Decider::new();
    steps(&mut d, 0, 60, &fakes);
    let (target, generation) = d.target(KEY).unwrap();
    for f in &mut fakes {
        f.still = true;
    }
    let plans = steps(&mut d, 60, 120, &fakes);
    let (t, g) = d.target(KEY).unwrap();
    assert_eq!(g, generation);
    assert!(close(t, target, 1_000));
    assert_eq!(plans["n1"].state, AlignState::Aligned);
}

#[test]
fn a_new_shift_is_a_new_generation_and_keeps_the_target() {
    let mut fakes = vec![Fake::new("n0", 0, 2, 30), Fake::new("n1", 4, 2, 30)];
    fakes[1].pts_offset = RESTAMP;
    let mut d = Decider::new();
    let before = steps(&mut d, 0, 60, &fakes);
    let (target, generation) = d.target(KEY).unwrap();
    let delay = delay_of(&before["n1"], &fakes[1], 59 * S);
    // The hop restarts with another offset.
    fakes[1].pts_offset = -123_456_789;
    let after = steps(&mut d, 60, 90, &fakes);
    let (t, g) = d.target(KEY).unwrap();
    assert!(g > generation);
    assert!(close(t, target, 1_000));
    assert_eq!(after["n1"].state, AlignState::Aligned);
    assert!(same_pts_shift(after["n1"].pts_shift, 123_456_789));
    assert!(close(
        delay_of(&after["n1"], &fakes[1], 89 * S),
        delay,
        1_000
    ));
    // No further generations once the shift is known.
    let later = steps(&mut d, 90, 100, &fakes);
    assert_eq!(later["n1"].generation, g);
}

#[test]
fn repeating_content_is_no_restamp() {
    // The pictures repeat every 8 s, and the fastest server starts after the others: its
    // first keyframes are newer than anything they recorded, so no run matches with equal
    // PTS yet, while the same pictures 8 s earlier are in their history. That is the loop,
    // not a hop 8 s off: nobody gets a shift.
    let mut fakes = vec![
        Fake::new("n0", 0, 2, 30),
        Fake::new("n1", 4, 2, 30),
        Fake::new("n2", 9, 2, 30),
    ];
    for f in &mut fakes {
        f.period = 8;
    }
    fakes[0].from = Some(40 * S);
    let mut d = Decider::new();
    for s in 0..80 {
        let present: Vec<Fake> = fakes
            .iter()
            .filter(|f| f.from.is_none_or(|from| s * S >= from))
            .cloned()
            .collect();
        for (_, p) in step(&mut d, s * S, &present) {
            assert_eq!(p.pts_shift, 0, "second {s}: {p:?}");
        }
    }
}

#[test]
fn a_loop_close_to_the_plans_timestamps_is_no_restamp() {
    // The pictures repeat every 30 s. The fastest server starts late; the others lag 20 and
    // 25 s, so its first keyframes are newer than anything they recorded, while the same
    // pictures 30 s earlier are in their history: one difference fits, 30 s off. That is the
    // loop (the others have not recorded the moments the pictures belong to), not a hop.
    let mut fakes = vec![
        Fake::new("n0", 0, 2, 30),
        Fake::new("n1", 20, 2, 30),
        Fake::new("n2", 25, 2, 30),
    ];
    for f in &mut fakes {
        f.period = 30;
    }
    fakes[0].from = Some(40 * S);
    let mut d = Decider::new();
    for s in 0..100 {
        let present: Vec<Fake> = fakes
            .iter()
            .filter(|f| f.from.is_none_or(|from| s * S >= from))
            .cloned()
            .collect();
        for (_, p) in step(&mut d, s * S, &present) {
            assert_eq!(p.pts_shift, 0, "second {s}: {p:?}");
        }
    }
}

#[test]
fn a_still_picture_with_few_keyframes_and_no_known_difference_is_no_match() {
    // Fewer candidates than the limit, every one of them fits: no match.
    let mut fakes = vec![Fake::new("n0", 0, 2, 30), Fake::new("n1", 4, 2, 30)];
    fakes[1].pts_offset = RESTAMP;
    for f in &mut fakes {
        f.still = true;
    }
    let mut d = Decider::new();
    for s in 0..30 {
        for (_, p) in step(&mut d, s * S, &fakes) {
            assert_eq!(p.pts_shift, 0, "second {s}: {p:?}");
            assert_ne!(p.state, AlignState::Aligned, "second {s}: {p:?}");
        }
    }
}

/// A relay changes its offset by `change` ticks (not a whole GOP) after the member was aligned
/// with offset `start`: it gets the new shift in a new generation, keeps its delay and the
/// target stays.
fn small_offset_change(start: i64, change: i64) {
    let mut fakes = vec![
        Fake::new("n0", 0, 2, 30),
        Fake::new("n1", 4, 2, 30),
        Fake::new("n2", 9, 2, 30),
    ];
    fakes[1].pts_offset = start;
    let mut d = Decider::new();
    let before = steps(&mut d, 0, 60, &fakes);
    let (target, generation) = d.target(KEY).unwrap();
    let delay = delay_of(&before["n1"], &fakes[1], 59 * S);
    assert!(same_pts_shift(before["n1"].pts_shift, -start));
    fakes[1].pts_offset = start + change;
    let after = steps(&mut d, 60, 90, &fakes);
    let (t, g) = d.target(KEY).unwrap();
    assert!(g > generation);
    assert!(close(t, target, 1_000), "{t} vs {target}");
    assert_eq!(after["n1"].state, AlignState::Aligned, "{:?}", after["n1"]);
    assert!(
        same_pts_shift(after["n1"].pts_shift, -start - change),
        "{}",
        after["n1"].pts_shift
    );
    assert!(close(
        delay_of(&after["n1"], &fakes[1], 89 * S),
        delay,
        1_000
    ));
    assert_eq!(after["n0"].pts_shift, 0);
    assert_eq!(after["n2"].pts_shift, 0);
}

#[test]
fn a_restamped_relay_that_moves_its_offset_a_little_gets_the_new_shift() {
    // 1.3 s: a relay with `continuous` timestamps that failed over and back.
    small_offset_change(RESTAMP, 117_000);
}

#[test]
fn a_relay_with_continuous_timestamps_that_moves_off_zero_gets_a_shift() {
    // The relay started on the source's own timestamps (offset 0) and moved 0.7 s back.
    small_offset_change(0, -63_000);
}

#[test]
fn a_member_whose_links_mostly_contradict_its_group_is_put_apart() {
    // 0-1 and 1-2 on equal PTS, 0-2 off by 5 s, 2-3 on equal PTS: the 0-2 link contradicts
    // the others, 2 still agrees with 1 and 3, so only that link is outvoted.
    let links = |pairs: &[(usize, usize, i64)], n: usize| {
        let mut l: Vec<Vec<(usize, i64)>> = vec![Vec::new(); n];
        for &(i, j, d) in pairs {
            l[i].push((j, d));
            l[j].push((i, norm(-d)));
        }
        l
    };
    let (groups, rel) = group(&links(
        &[(0, 1, 0), (1, 2, 0), (0, 2, 450_000), (2, 3, 0)],
        4,
    ));
    assert_eq!(groups, vec![vec![0, 1, 2, 3]]);
    assert!(rel.iter().all(|r| *r == 0), "{rel:?}");
    // A member linked to two others at a difference neither of them shares with the rest is
    // put apart, and the others keep their shifts.
    let (groups, rel) = group(&links(
        &[
            (0, 1, 0),
            (1, 2, 0),
            (0, 2, 0),
            (3, 0, 9_000),
            (3, 1, 18_000),
            (3, 2, 27_000),
        ],
        4,
    ));
    assert_eq!(groups, vec![vec![0, 1, 2], vec![3]]);
    assert_eq!(&rel[..3], &[0, 0, 0]);
    // A consistent restamp: shifts as the links say.
    let (groups, rel) = group(&links(&[(0, 1, 1_000), (1, 2, 2_000), (0, 2, 3_000)], 3));
    assert_eq!(groups, vec![vec![0, 1, 2]]);
    assert_eq!(rel, vec![0, -1_000, -3_000]);
}

#[test]
fn a_member_off_the_timeline_for_a_minute_forgets_its_shift() {
    let mut fakes = vec![
        Fake::new("n0", 0, 2, 30),
        Fake::new("n1", 4, 2, 30),
        Fake::new("n2", 9, 2, 30),
    ];
    fakes[1].pts_offset = RESTAMP;
    let mut d = Decider::new();
    let before = steps(&mut d, 0, 60, &fakes);
    assert!(same_pts_shift(before["n1"].pts_shift, -RESTAMP));
    // Another encode for a while: the old shift stays at first, then goes.
    let timeline = fakes[1].timeline;
    fakes[1].timeline = timeline + 9;
    let soon = steps(&mut d, 60, 90, &fakes);
    assert_ne!(soon["n1"].state, AlignState::Aligned);
    assert!(same_pts_shift(soon["n1"].pts_shift, -RESTAMP));
    let later = steps(&mut d, 90, 140, &fakes);
    assert_eq!(later["n1"].pts_shift, 0, "{:?}", later["n1"]);
    // Back on the encode: matched again with its shift.
    fakes[1].timeline = timeline;
    let back = steps(&mut d, 140, 180, &fakes);
    assert_eq!(back["n1"].state, AlignState::Aligned, "{:?}", back["n1"]);
    assert!(same_pts_shift(back["n1"].pts_shift, -RESTAMP));
}

#[test]
fn a_member_that_applies_no_shifts_gets_none() {
    // Two older members on different timestamps: the plan is on those of the first.
    let mut old_hop = Fake::new("n1", 4, 2, 30);
    old_hop.pts_offset = RESTAMP;
    old_hop.shifts = false;
    let mut old = Fake::new("n0", 0, 2, 30);
    old.shifts = false;
    let fakes = [old, old_hop, Fake::new("n2", 9, 2, 30)];
    let mut d = Decider::new();
    let plans = steps(&mut d, 0, 60, &fakes);
    assert_eq!(plans["n1"].pts_shift, 0);
    assert_eq!(plans["n1"].state, AlignState::DifferentSource);
    assert_eq!(plans["n0"].state, AlignState::Aligned);
    assert_eq!(plans["n2"].state, AlignState::Aligned);
    assert!(close(d.target(KEY).unwrap().0, 11 * S, 1_000));
}

#[test]
fn a_new_decider_keeps_the_shifts_the_members_apply() {
    let mut fakes = vec![Fake::new("n0", 0, 2, 30), Fake::new("n1", 6, 2, 30)];
    fakes[0].pts_offset = RESTAMP;
    let mut old = Decider::new();
    let plans = steps(&mut old, 0, 100, &fakes);
    let (target, generation) = old.target(KEY).unwrap();
    for f in &mut fakes {
        let p = &plans[f.node];
        f.applied = Some(Applied {
            generation: p.generation,
            anchor: p.anchor.unwrap(),
            next: None,
            pts_shift: p.pts_shift,
        });
    }
    let mut new = Decider::new();
    let after = steps(&mut new, 100, 110, &fakes);
    let (t, g) = new.target(KEY).unwrap();
    assert_eq!(g, generation);
    assert!(close(t, target, 1_000));
    for f in &fakes {
        assert_eq!(after[f.node].pts_shift, plans[f.node].pts_shift);
        assert!(close(
            delay_of(&after[f.node], f, 109 * S),
            delay_of(&plans[f.node], f, 109 * S),
            1_000
        ));
    }
}

/// Random intervals: up to eight members, lags to 40 s, windows of 1 to 45 s.
fn intervals() -> impl Strategy<Value = Vec<Interval>> {
    prop::collection::vec((0..40_000i64, 0..5_000i64, 1_000..45_000i64), 1..8).prop_map(|v| {
        v.into_iter()
            .map(|(lag, floor, width)| Interval {
                lo: (lag + floor) * 1000,
                hi: (lag + floor + width) * 1000,
            })
            .collect()
    })
}

fn most(intervals: &[Interval]) -> usize {
    intervals
        .iter()
        .flat_map(|i| [i.lo, i.hi])
        .map(|t| count(intervals, t, 0))
        .max()
        .unwrap_or(0)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn the_chosen_target_is_in_the_most_intervals_and_the_smallest_such(
        intervals in intervals()
    ) {
        let (t, n) = best_target(&intervals, None, None).unwrap();
        prop_assert_eq!(count(&intervals, t, 0), n);
        prop_assert_eq!(n, most(&intervals));
        for lo in intervals.iter().map(|i| i.lo).filter(|lo| *lo < t) {
            prop_assert!(count(&intervals, lo, 0) < n);
        }
        prop_assert_eq!(requested_target(&intervals, None, Request::Tighten), Some(t));
    }

    #[test]
    fn an_optimal_target_never_moves(intervals in intervals(), pick in 0usize..16) {
        // Any target inside the most intervals stays: no rise, and `fit` keeps it.
        let n = most(&intervals);
        let optimal: Vec<i64> = intervals
            .iter()
            .flat_map(|i| [i.lo, i.hi, (i.lo + i.hi) / 2])
            .filter(|t| count(&intervals, *t, 0) == n)
            .collect();
        let current = optimal[pick % optimal.len()];
        prop_assert_eq!(rise_target(&intervals, current), None);
        prop_assert_eq!(
            requested_target(&intervals, Some(current), Request::Fit),
            Some(current)
        );
    }

    #[test]
    fn a_rise_fits_more_and_stays_within_every_fitting_maximum(
        intervals in intervals(),
        current in 0..90_000_000i64
    ) {
        if let Some(t) = rise_target(&intervals, current) {
            prop_assert!(t > current);
            prop_assert!(count(&intervals, t, 0) > count(&intervals, current, MARGIN_US));
            for i in intervals.iter().filter(|i| i.holds(current, MARGIN_US)) {
                prop_assert!(t <= i.hi);
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    /// Servers arriving late, leaving and coming back, under jitter and drifting clocks:
    /// never more than one automatic move per guard period, and the aligned servers stay
    /// together.
    #[test]
    fn noisy_facts_move_the_target_at_most_once_per_guard_period(
        seed in 0u64..1_000_000,
        lags in prop::collection::vec(0..40_000i64, 2..6),
        late in prop::collection::vec(0..900i64, 2..6),
    ) {
        let mut rng = Rng::new(seed);
        let nodes = lags
            .iter()
            .enumerate()
            .map(|(i, lag)| {
                let lag = if i == 0 { 0.0 } else { *lag as f64 / 1000.0 };
                spec(&mut rng, lag, 2.0, 45.0)
            })
            .collect();
        let mut sc = Scenario::new(seed, nodes, 1500);
        sc.jitter_us = 5_000;
        for (i, at) in late.iter().enumerate().take(lags.len()).skip(1) {
            sc.events.push((0, Event::Down(i)));
            sc.events.push((*at, Event::Up(i)));
        }
        sc.events.sort_by_key(|(at, _)| *at);
        let out = run(&sc);
        for w in out.moves.windows(2) {
            prop_assert!(w[1] - w[0] >= GUARD_US / S, "{:?}", out.moves);
        }
        prop_assert!(out.violations.is_empty(), "{:?}", out.violations);
    }
}
