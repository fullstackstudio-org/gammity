//! The member's fallback and the persistence of the plans.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use gammity_core::align::{
    AlignState, AlignStatus, Anchor as CoreAnchor, Facts, LiveEdge, Schedule,
};

use super::*;
use crate::cluster::align::exchange::{Now, WireAnchor, WireMember, schedule_of};
use crate::cluster::align::plan::Policy;
use crate::cluster::align::testing::FakeStreams;
use crate::cluster::align::{LocalStream, MemberPlan};

fn stream(key: &str, now: &Now) -> LocalStream {
    let facts = Facts {
        state: AlignState::Aligned,
        edge: Some(LiveEdge {
            pts: 900_000,
            at: now.instant,
        }),
        floor: Duration::from_secs(2),
        max: Duration::from_secs(30),
        delay: Some(Duration::from_secs(11)),
        ..Facts::default()
    };
    LocalStream {
        key: key.to_owned(),
        stream: key.to_owned(),
        status: Arc::new(AlignStatus {
            facts,
            input: Some("a".to_owned()),
            ..AlignStatus::default()
        }),
        schedule: None,
        policy: Policy::default(),
    }
}

fn wire(key: &str, generation: u64, now: &Now) -> WirePlan {
    WirePlan {
        key: key.to_owned(),
        generation,
        anchor: Some(WireAnchor {
            pts: 900_000,
            at_us: now.us + 11_000_000,
            rate_ppb: 250,
        }),
        next: None,
        pts_shift: 0,
        state: "aligned".to_owned(),
        reason: None,
        reason_ms: None,
        target_us: Some(11_000_000),
        members: vec![WireMember {
            node: "n2".to_owned(),
            state: "aligned".to_owned(),
            reason: None,
            lag_us: Some(9_000_000),
            delay_us: Some(2_000_000),
            error_us: None,
            floor_us: Some(2_000_000),
            max_us: Some(30_000_000),
            present: true,
            clock_bound_us: None,
        }],
    }
}

fn plan_of(w: &WirePlan, now: &Now) -> MemberPlan {
    MemberPlan {
        schedule: schedule_of(now, w),
        wire: w.clone(),
    }
}

fn rig(keys: &[&str]) -> (Align, Arc<FakeStreams>, Now) {
    let align = Align::new();
    let fake = Arc::new(FakeStreams::default());
    let now = Now::take();
    *fake.streams.lock().unwrap() = keys.iter().map(|k| stream(k, &now)).collect();
    align.set_streams(Some(fake.clone()));
    (align, fake, now)
}

fn applied(fake: &FakeStreams) -> Vec<(String, Option<Schedule>)> {
    fake.applied.lock().unwrap().clone()
}

#[tokio::test(start_paused = true)]
async fn a_member_holds_its_delay_when_no_decider_spoke_for_ten_minutes() {
    let (align, fake, now) = rig(&["news"]);
    let w = wire("news", 3, &now);
    align.apply(fake.as_ref(), vec![plan_of(&w, &now)]);
    assert_eq!(applied(&fake).len(), 1);
    // Within the ten minutes the plan stands, whatever its rate.
    tokio::time::advance(NO_DECIDER_HOLD - Duration::from_secs(1)).await;
    align.hold_without_decider(Instant::now());
    assert_eq!(applied(&fake).len(), 1);
    tokio::time::advance(Duration::from_secs(2)).await;
    align.hold_without_decider(Instant::now());
    let all = applied(&fake);
    assert_eq!(all.len(), 2);
    let hold = all[1].1.unwrap();
    // The picture at the live edge keeps going out one delay after it arrived; a newer
    // generation, the rate of the plan, nothing planned next.
    assert_eq!(hold.generation, 4);
    assert_eq!(hold.anchor.pts, 900_000);
    assert_eq!(hold.anchor.at, now.instant + Duration::from_secs(11));
    assert_eq!(hold.anchor.rate_ppb, 250);
    assert!(hold.next.is_none());
    // Once is enough.
    align.hold_without_decider(Instant::now());
    assert_eq!(applied(&fake).len(), 2);
    // A plan that comes in takes the key back (even one that looks like the old plan).
    let later = Now::take();
    align.apply(fake.as_ref(), vec![plan_of(&w, &later)]);
    let all = applied(&fake);
    assert_eq!(all.len(), 3);
    assert_eq!(all[2].1.unwrap().generation, 3);
    align.hold_without_decider(Instant::now());
    assert_eq!(applied(&fake).len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_key_missing_from_an_exchange_keeps_the_schedule_it_has() {
    let (align, fake, now) = rig(&["news", "sport"]);
    align.apply(
        fake.as_ref(),
        vec![
            plan_of(&wire("news", 3, &now), &now),
            plan_of(&wire("sport", 7, &now), &now),
        ],
    );
    // A decider that waits to take over `news` sends nothing for it.
    align.apply(fake.as_ref(), vec![plan_of(&wire("sport", 8, &now), &now)]);
    let streams = fake.streams.lock().unwrap().clone();
    let news = streams.iter().find(|s| s.key == "news").unwrap();
    assert_eq!(news.schedule.unwrap().generation, 3);
    let sport = streams.iter().find(|s| s.key == "sport").unwrap();
    assert_eq!(sport.schedule.unwrap().generation, 8);
    assert!(
        applied(&fake)
            .iter()
            .all(|(k, _)| k == "news" || k == "sport")
    );
    // Silence for the plan that was never refreshed counts from its last plan.
    tokio::time::advance(NO_DECIDER_HOLD + Duration::from_secs(1)).await;
    align.hold_without_decider(Instant::now());
    let last: Vec<String> = applied(&fake)
        .iter()
        .rev()
        .take(2)
        .map(|(k, _)| k.clone())
        .collect();
    assert!(last.contains(&"news".to_owned()) && last.contains(&"sport".to_owned()));
}

#[tokio::test]
async fn the_plans_are_written_and_a_new_node_restores_them() {
    let dir = std::env::temp_dir().join(format!("gammity-align-runtime-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let align = Align::in_data_dir(&dir);
    let fake = Arc::new(FakeStreams::default());
    let now = Now::take();
    *fake.streams.lock().unwrap() = vec![stream("news", &now)];
    align.set_streams(Some(fake.clone()));
    align.apply(fake.as_ref(), vec![plan_of(&wire("news", 5, &now), &now)]);
    align.persist(true);
    assert!(dir.join("align").join("plans.json").exists());
    // A restart: the file is read at the start and what it holds goes to the decider.
    let again = Align::in_data_dir(&dir);
    let tables = again.restored_tables();
    let t = &tables["news"];
    assert_eq!(t.generation, 5);
    assert_eq!(t.target_us, Some(11_000_000));
    assert_eq!(t.members[0].node, "n2");
    assert_eq!(t.members[0].lag_us, 9_000_000);
    // What this run heard since wins over the file.
    let fake2 = Arc::new(FakeStreams::default());
    *fake2.streams.lock().unwrap() = vec![stream("news", &now)];
    again.set_streams(Some(fake2.clone()));
    again.apply(fake2.as_ref(), vec![plan_of(&wire("news", 9, &now), &now)]);
    assert_eq!(again.restored_tables()["news"].generation, 9);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_hold_needs_a_plan_and_a_live_edge() {
    let now = Now::take();
    let mut s = stream("news", &now);
    assert!(hold_schedule(&s).is_none(), "no plan");
    s.schedule = Some(Schedule::new(
        2,
        CoreAnchor {
            pts: 1,
            at: now.instant,
            rate_ppb: 0,
        },
    ));
    assert_eq!(hold_schedule(&s).unwrap().generation, 3);
    let mut facts = s.status.facts.clone();
    facts.edge = None;
    s.status = Arc::new(AlignStatus {
        facts,
        ..AlignStatus::default()
    });
    assert!(hold_schedule(&s).is_none(), "no content yet");
}

#[test]
fn a_hold_keeps_the_delay_of_a_member_with_a_pts_shift() {
    // The live edge is in the member's own PTS; the anchor of a schedule is in the shifted
    // PTS of the plan. The hold must send the picture at the edge `delay` after it arrived.
    let now = Now::take();
    let mut s = stream("news", &now);
    let shift = -(1i64 << 32) + 12_345;
    let mut old = Schedule::new(
        2,
        CoreAnchor {
            pts: 1,
            at: now.instant,
            rate_ppb: 0,
        },
    );
    old.pts_shift = shift;
    s.schedule = Some(old);
    let hold = hold_schedule(&s).unwrap();
    assert_eq!(hold.pts_shift, shift);
    let edge = s.status.facts.edge.unwrap();
    let delay = s.status.facts.delay.unwrap();
    let shifted = hold.shifted(edge.pts);
    assert_eq!(hold.anchor_for(shifted).time_of(shifted), edge.at + delay);
}

#[test]
fn an_actor_name_is_cut_and_stripped_of_control_characters() {
    assert_eq!(sanitize_actor("  ad\u{0}min\n\u{1b}[31m  "), "admin[31m");
    let long = "x".repeat(500);
    assert_eq!(sanitize_actor(&long).chars().count(), ACTOR_MAX_CHARS);
    // Multi-byte characters are cut on a character boundary.
    let wide = "\u{e9}".repeat(100);
    assert_eq!(sanitize_actor(&wide).chars().count(), ACTOR_MAX_CHARS);
    assert_eq!(sanitize_actor(""), "");
}

#[test]
fn a_forwarded_actor_names_the_verified_sender_not_the_body() {
    assert_eq!(forwarded_actor("alice", "n2"), "alice via n2");
    assert_eq!(forwarded_actor("", "n2"), "unknown via n2");
    // A peer cannot pass for the automatic rise or for another node.
    assert_eq!(forwarded_actor("auto", "n2"), "auto via n2");
    let spoof = format!("{}\nvia n1", "y".repeat(200));
    let actor = forwarded_actor(&spoof, "n2");
    assert!(actor.ends_with(" via n2"), "{actor}");
    assert!(!actor.contains('\n'));
    assert!(actor.chars().count() <= ACTOR_MAX_CHARS + " via ".len() + ACTOR_MAX_CHARS);
}

#[test]
fn a_retarget_without_a_decider_here_is_not_queued() {
    let align = Align::new();
    assert!(!align.queue_retarget(&["news".to_owned()], Request::Tighten, "admin"));
}

#[tokio::test(start_paused = true)]
async fn a_new_generation_with_a_coordinated_change_counts_as_a_retarget() {
    use crate::cluster::align::exchange::WireNext;
    let (align, fake, now) = rig(&["news"]);
    let first = wire("news", 3, &now);
    align.apply(fake.as_ref(), vec![plan_of(&first, &now)]);
    assert_eq!(align.retargets_of("news"), 0, "the first plan is no move");
    // The same plan again, and a re-anchored one of the same generation: no move.
    align.apply(fake.as_ref(), vec![plan_of(&first, &now)]);
    let mut shifted = first;
    shifted.anchor.as_mut().unwrap().at_us += 40;
    align.apply(fake.as_ref(), vec![plan_of(&shifted, &now)]);
    assert_eq!(align.retargets_of("news"), 0);
    // A decider moves the target: a new generation that carries the change.
    let mut moved = shifted.clone();
    moved.generation = 4;
    moved.next = Some(WireNext {
        from_pts: 990_000,
        anchor: moved.anchor.unwrap(),
    });
    align.apply(fake.as_ref(), vec![plan_of(&moved, &now)]);
    assert_eq!(align.retargets_of("news"), 1);
    // Sent again, and refined within the generation: still one.
    align.apply(fake.as_ref(), vec![plan_of(&moved, &now)]);
    assert_eq!(align.retargets_of("news"), 1);
    assert_eq!(align.retargets_of("other"), 0);
    assert!(align.plan_age("news").is_some());
    assert!(align.plan_age("other").is_none());
}
