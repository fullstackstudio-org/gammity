//! Tests of the pure scheduler: unit tests per rule, property tests over random clusters
//! (capacity, constraints, anti-affinity, stickiness, totality, determinism, adoption) and
//! the performance bound (5,000 jobs over 64 nodes).

#![allow(clippy::unwrap_used, clippy::cast_precision_loss)]

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;

use super::*;
use crate::cluster::capacity::{Reported, utilisation};
use crate::cluster::jobs::JobKind;

pub(crate) fn job(id: &str, group: &[&str]) -> Job {
    Job {
        id: id.to_owned(),
        kind: JobKind::Ingest,
        subject: id.to_owned(),
        group: "g".to_owned(),
        candidates: group.iter().map(|s| (*s).to_owned()).collect(),
        priority: 0,
        demand: Demand {
            cpu: 1.0,
            mbps_in: 10.0,
            mbps_out: 10.0,
            dvr_gb: 0.0,
        },
        adapters: Vec::new(),
        zone: None,
        exclusive: Vec::new(),
        spread: None,
        slow_stop: false,
        transcode: None,
        transcode_by_node: BTreeMap::new(),
        near: None,
        refused: std::collections::BTreeMap::new(),
    }
}

fn exclusive(mut j: Job) -> Job {
    j.exclusive = vec!["push output mc (udp)".to_owned()];
    j
}

pub(super) fn settings() -> Settings {
    Settings::for_lease(3000, RebalanceMode::Manual)
}

fn run(jobs: &[Job], nodes: &[NodeFacts], previous: &Table, now_ms: u64) -> Output {
    run_with(
        jobs,
        nodes,
        previous,
        now_ms,
        &Requests::default(),
        &settings(),
    )
}

fn run_with(
    jobs: &[Job],
    nodes: &[NodeFacts],
    previous: &Table,
    now_ms: u64,
    requests: &Requests,
    settings: &Settings,
) -> Output {
    schedule(Input {
        jobs,
        nodes,
        previous,
        term: previous.term.max(1),
        now_ms,
        term_age_ms: 1_000_000,
        settings,
        requests,
        last_auto_ms: None,
        upgrades: &crate::cluster::scheduler::GpuUpgrades::default(),
    })
}

fn node_of<'a>(out: &'a Output, job: &str) -> Option<&'a str> {
    out.table.entries.get(job).map(|e| e.node.as_str())
}

fn capped(id: &str, cpu: f64) -> NodeFacts {
    let mut n = NodeFacts::up(id);
    n.capacity = [Some(cpu), None, None, None];
    n
}

/// The reports nodes would send after applying `table` (every job on air).
fn report(nodes: &mut [NodeFacts], table: &Table) {
    for n in nodes.iter_mut() {
        n.table = table.version();
        n.jobs = table
            .jobs_of(&n.id)
            .map(|(id, e, handover)| {
                (
                    id.to_owned(),
                    Reported {
                        generation: e.generation,
                        state: JobState::Running,
                        handover,
                        mbps: None,
                    },
                )
            })
            .collect();
    }
}

#[test]
fn jobs_spread_by_free_capacity_and_ties_go_to_the_lower_id() {
    let nodes = [capped("a", 4.0), capped("b", 4.0), capped("c", 8.0)];
    let jobs: Vec<Job> = (0..4)
        .map(|i| job(&format!("j{i}"), &["a", "b", "c"]))
        .collect();
    let out = run(&jobs, &nodes, &Table::default(), 0);
    let placed: Vec<_> = jobs.iter().map(|j| node_of(&out, &j.id).unwrap()).collect();
    // c has the most room; then a ties with c (fewer jobs wins), b ties with c (fewer jobs
    // wins again), and c has the most room left.
    assert_eq!(placed, ["c", "a", "b", "c"]);
    assert!(out.table.pending.is_empty());
    assert_eq!(out.table.generation, 1);
    assert!(out.moves.iter().all(|m| m.cause == MoveCause::Placed));
}

#[test]
fn pending_jobs_say_why() {
    let mut a = capped("a", 1.0);
    a.tuners.insert("sat1".to_owned());
    let nodes = [a, capped("b", 1.0)];
    let mut tuner = job("tuner", &["a", "b"]);
    tuner.adapters = vec!["sat2".to_owned()];
    let nogroup = job("nogroup", &[]);
    let big = {
        let mut j = job("big", &["a", "b"]);
        j.demand.cpu = 2.0;
        j
    };
    let out = run(&[tuner, nogroup, big], &nodes, &Table::default(), 0);
    let code = |id: &str| out.table.pending[id].code;
    assert_eq!(code("tuner"), PendingCode::NoCandidates);
    assert!(
        out.table.pending["tuner"]
            .message
            .contains("no adapter sat2")
    );
    assert_eq!(code("nogroup"), PendingCode::NoGroup);
    assert_eq!(code("big"), PendingCode::NoCapacity);
    assert!(out.table.entries.is_empty());
}

#[test]
fn higher_priority_wins_under_scarcity() {
    let nodes = [capped("a", 2.0)];
    let mut jobs: Vec<Job> = (0..4).map(|i| job(&format!("j{i}"), &["a"])).collect();
    jobs[3].priority = 10;
    jobs[2].priority = 5;
    let out = run(&jobs, &nodes, &Table::default(), 0);
    let placed: BTreeSet<&str> = out.table.entries.keys().map(String::as_str).collect();
    assert_eq!(placed, BTreeSet::from(["j2", "j3"]));
    assert_eq!(out.table.pending["j0"].code, PendingCode::NoCapacity);
}

#[test]
fn a_stable_cluster_keeps_its_table_and_generation() {
    let nodes = [capped("a", 4.0), capped("b", 4.0)];
    let jobs: Vec<Job> = (0..3).map(|i| job(&format!("j{i}"), &["a", "b"])).collect();
    let first = run(&jobs, &nodes, &Table::default(), 0);
    let second = run(&jobs, &nodes, &first.table, 1000);
    assert_eq!(second.table, first.table);
    assert!(second.moves.is_empty());
    // A new node with much more room changes nothing either.
    let more = [capped("a", 4.0), capped("b", 4.0), capped("c", 64.0)];
    let jobs3: Vec<Job> = (0..3)
        .map(|i| job(&format!("j{i}"), &["a", "b", "c"]))
        .collect();
    let third = run(&jobs3, &more, &first.table, 2000);
    assert_eq!(third.table.entries, first.table.entries);
}

#[test]
fn failover_is_immediate_for_shared_jobs_and_fenced_for_exclusive_ones() {
    let mut nodes = vec![NodeFacts::up("a"), NodeFacts::up("b")];
    let jobs = &[job("news", &["a", "b"]), exclusive(job("tv", &["a", "b"]))];
    let first = run(jobs, &nodes, &Table::default(), 0);
    assert_eq!(node_of(&first, "news"), Some("a"));
    assert_eq!(node_of(&first, "tv"), Some("b"));
    report(&mut nodes, &first.table);
    // b goes down: tv stays on b until the fence has passed.
    nodes[1].health = Health::Down;
    nodes[1].seen_ms_ago = Some(4000);
    let s = settings();
    let second = run(jobs, &nodes, &first.table, 4000);
    assert_eq!(node_of(&second, "tv"), Some("b"));
    assert_eq!(second.table, first.table);
    nodes[1].seen_ms_ago = Some(s.fence_ms);
    let third = run(jobs, &nodes, &second.table, 10_000);
    assert_eq!(node_of(&third, "tv"), Some("a"));
    let m = third.moves.iter().find(|m| m.job == "tv").unwrap();
    assert_eq!(
        (m.from.as_deref(), m.cause),
        (Some("b"), MoveCause::Failover)
    );
    // a goes down: news moves at once.
    report(&mut nodes, &third.table);
    nodes[1].health = Health::Up;
    nodes[1].seen_ms_ago = Some(0);
    nodes[0].health = Health::Down;
    nodes[0].seen_ms_ago = Some(4000);
    let fourth = run(jobs, &nodes, &third.table, 14_000);
    assert_eq!(node_of(&fourth, "news"), Some("b"));
    assert_eq!(node_of(&fourth, "tv"), Some("a"), "still fenced");
}

#[test]
fn a_node_that_comes_back_within_the_fence_keeps_its_exclusive_job() {
    let mut nodes = vec![NodeFacts::up("a"), NodeFacts::up("b")];
    let jobs = [exclusive(job("tv", &["a", "b"]))];
    let first = run(&jobs, &nodes, &Table::default(), 0);
    report(&mut nodes, &first.table);
    nodes[0].health = Health::Down;
    nodes[0].seen_ms_ago = Some(4100);
    let second = run(&jobs, &nodes, &first.table, 4100);
    nodes[0].health = Health::Up;
    nodes[0].seen_ms_ago = Some(0);
    let third = run(&jobs, &nodes, &second.table, 5500);
    assert_eq!(third.table, first.table);
}

#[test]
fn an_exclusive_job_that_a_live_node_still_reports_is_not_placed_twice() {
    // A node outside the job's group (it left the group) still runs it.
    let mut nodes = vec![NodeFacts::up("a"), NodeFacts::up("b")];
    let tv = exclusive(job("tv", &["a", "b"]));
    let first = run(std::slice::from_ref(&tv), &nodes, &Table::default(), 0);
    assert_eq!(node_of(&first, "tv"), Some("a"));
    report(&mut nodes, &first.table);
    let moved = exclusive(job("tv", &["b"]));
    let second = run(std::slice::from_ref(&moved), &nodes, &first.table, 1000);
    assert_eq!(second.table.pending["tv"].code, PendingCode::Stopping);
    assert_eq!(second.table.pending["tv"].node.as_deref(), Some("a"));
    // a applied the new table but still reports the job (its report is late): wait.
    nodes[0].table = second.table.version();
    let third = run(std::slice::from_ref(&moved), &nodes, &second.table, 2000);
    assert_eq!(third.table.pending["tv"].code, PendingCode::Stopping);
    // a stopped it.
    report(&mut nodes, &third.table);
    let fourth = run(std::slice::from_ref(&moved), &nodes, &third.table, 3000);
    assert_eq!(node_of(&fourth, "tv"), Some("b"));
}

#[test]
fn drain_moves_one_job_at_a_time_make_before_break() {
    let mut nodes = vec![capped("a", 8.0), capped("b", 8.0)];
    let jobs = [job("j1", &["a", "b"]), job("j2", &["a", "b"])];
    let mut first = run(&jobs, &nodes, &Table::default(), 0);
    // Both on a (a drained-to-be node), by hand.
    for e in first.table.entries.values_mut() {
        e.node = "a".to_owned();
    }
    report(&mut nodes, &first.table);
    nodes[0].draining = true;
    let second = run(&jobs, &nodes, &first.table, 1000);
    let handing: Vec<_> = second
        .table
        .entries
        .iter()
        .filter(|(_, e)| e.handover_from.is_some())
        .map(|(id, e)| (id.as_str(), e.node.as_str(), e.handover_from.as_deref()))
        .collect();
    assert_eq!(handing, [("j1", "b", Some("a"))]);
    assert_eq!(second.moves.len(), 1);
    assert_eq!(second.moves[0].cause, MoveCause::Drain);
    // Nothing more moves until b has j1 on air.
    let mut reports = nodes.clone();
    report(&mut reports, &second.table);
    reports[1].jobs.get_mut("j1").unwrap().state = JobState::Starting;
    let third = run(&jobs, &reports, &second.table, 2000);
    assert_eq!(third.table, second.table);
    reports[1].jobs.get_mut("j1").unwrap().state = JobState::Running;
    let fourth = run(&jobs, &reports, &third.table, 3000);
    assert_eq!(fourth.table.entries["j1"].handover_from, None);
    assert_eq!(fourth.table.entries["j2"].node, "b");
    assert_eq!(
        fourth.table.entries["j2"].handover_from.as_deref(),
        Some("a")
    );
}

#[test]
fn a_handover_ends_after_the_timeout_without_a_report() {
    let mut nodes = vec![NodeFacts::up("a"), NodeFacts::up("b")];
    let jobs = [job("j", &["a", "b"])];
    let first = run(&jobs, &nodes, &Table::default(), 0);
    report(&mut nodes, &first.table);
    nodes[0].draining = true;
    let second = run(&jobs, &nodes, &first.table, 1000);
    assert!(second.table.entries["j"].handover_from.is_some());
    let s = settings();
    let third = run(&jobs, &nodes, &second.table, 1000 + s.handover_timeout_ms);
    assert_eq!(third.table.entries["j"].handover_from, None);
}

#[test]
fn draining_an_exclusive_job_is_break_before_make() {
    let mut nodes = vec![NodeFacts::up("a"), NodeFacts::up("b")];
    let jobs = [exclusive(job("tv", &["a", "b"]))];
    let first = run(&jobs, &nodes, &Table::default(), 0);
    assert_eq!(node_of(&first, "tv"), Some("a"));
    report(&mut nodes, &first.table);
    nodes[0].draining = true;
    let second = run(&jobs, &nodes, &first.table, 1000);
    let p = &second.table.pending["tv"];
    assert_eq!(
        (p.code, p.node.as_deref(), p.target.as_deref()),
        (PendingCode::Stopping, Some("a"), Some("b"))
    );
    assert_eq!(second.moves[0].cause, MoveCause::Drain);
    // a has not applied the table yet: still waiting.
    let third = run(&jobs, &nodes, &second.table, 2000);
    assert!(third.table.entries.is_empty());
    report(&mut nodes, &third.table);
    let fourth = run(&jobs, &nodes, &third.table, 3000);
    assert_eq!(node_of(&fourth, "tv"), Some("b"));
    assert!(fourth.moves.is_empty(), "announced when it left a");
}

#[test]
fn manual_moves_are_checked() {
    let nodes = vec![capped("a", 2.0), capped("b", 2.0), capped("c", 0.5)];
    let jobs = [job("j", &["a", "b", "c"])];
    let first = run(&jobs, &nodes, &Table::default(), 0);
    let on = node_of(&first, "j").unwrap().to_owned();
    let req = |to: Option<&str>, job: &str| Requests {
        moves: vec![MoveRequest {
            job: job.to_owned(),
            to: to.map(str::to_owned),
        }],
        rebalance: false,
    };
    let s = settings();
    let out = run_with(&jobs, &nodes, &first.table, 1000, &req(Some("c"), "j"), &s);
    assert!(
        out.refused[0].reason.contains("cannot take it"),
        "{:?}",
        out.refused
    );
    let out = run_with(&jobs, &nodes, &first.table, 1000, &req(Some(&on), "j"), &s);
    assert!(
        out.refused[0].reason.contains("already"),
        "{:?}",
        out.refused
    );
    let out = run_with(&jobs, &nodes, &first.table, 1000, &req(None, "nope"), &s);
    assert_eq!(out.refused[0].reason, "no such job");
    let out = run_with(&jobs, &nodes, &first.table, 1000, &req(None, "j"), &s);
    assert!(out.refused.is_empty());
    let e = &out.table.entries["j"];
    assert_ne!(e.node, on);
    assert_eq!(e.handover_from.as_deref(), Some(on.as_str()));
    assert_eq!(out.moves[0].cause, MoveCause::Manual);
}

#[test]
fn rebalance_moves_jobs_from_hot_to_cold_nodes() {
    let nodes = vec![capped("a", 6.0), capped("b", 6.0)];
    let jobs: Vec<Job> = (0..6).map(|i| job(&format!("j{i}"), &["a", "b"])).collect();
    let mut first = run(&jobs, &nodes, &Table::default(), 0);
    for e in first.table.entries.values_mut() {
        e.node = "a".to_owned();
    }
    let s = settings();
    let preview = run_with(
        &jobs,
        &nodes,
        &first.table,
        1000,
        &Requests {
            moves: Vec::new(),
            rebalance: true,
        },
        &s,
    );
    let moved: Vec<_> = preview
        .moves
        .iter()
        .filter(|m| m.cause == MoveCause::Rebalance)
        .collect();
    assert_eq!(moved.len(), 3, "{:?}", preview.moves);
    // Without a request nothing moves (manual mode).
    let idle = run(&jobs, &nodes, &first.table, 1000);
    assert_eq!(idle.table, first.table);
    // Auto mode moves one job at a time, only above 85%.
    let auto = Settings {
        rebalance: RebalanceMode::Auto,
        ..settings()
    };
    let out = run_with(
        &jobs,
        &nodes,
        &first.table,
        1000,
        &Requests::default(),
        &auto,
    );
    assert!(out.auto_moved);
    assert_eq!(out.moves.len(), 1);
    let calm: Vec<Job> = jobs[..4].to_vec();
    let mut table = first.table.clone();
    table
        .entries
        .retain(|id, _| calm.iter().any(|j| j.id == *id));
    let out = run_with(&calm, &nodes, &table, 1000, &Requests::default(), &auto);
    assert!(!out.auto_moved, "67% is not hot");
}

#[test]
fn exclusive_jobs_never_move_for_balance() {
    let nodes = vec![capped("a", 10.0), capped("b", 10.0)];
    let jobs: Vec<Job> = (0..6)
        .map(|i| exclusive(job(&format!("j{i}"), &["a", "b"])))
        .collect();
    let mut first = run(&jobs, &nodes, &Table::default(), 0);
    for e in first.table.entries.values_mut() {
        e.node = "a".to_owned();
    }
    let out = run_with(
        &jobs,
        &nodes,
        &first.table,
        1000,
        &Requests {
            moves: Vec::new(),
            rebalance: true,
        },
        &settings(),
    );
    assert!(out.moves.is_empty());
}

#[test]
fn adoption_rebuilds_the_table_with_a_handover_in_flight() {
    let mut nodes = vec![NodeFacts::up("a"), NodeFacts::up("b")];
    let jobs = [job("j", &["a", "b"]), job("k", &["a", "b"])];
    let first = run(&jobs, &nodes, &Table::default(), 0);
    report(&mut nodes, &first.table);
    nodes[0].draining = true;
    let second = run(&jobs, &nodes, &first.table, 1000);
    report(&mut nodes, &second.table);
    // b does not have j on air yet: the handover goes on under the new controller.
    nodes[1].jobs.get_mut("j").unwrap().state = JobState::Starting;
    let adopted = adopt(&nodes, &jobs, 9, 5000);
    let strip = |t: &Table| -> BTreeMap<String, (String, u64, Option<String>)> {
        t.entries
            .iter()
            .map(|(k, e)| {
                (
                    k.clone(),
                    (e.node.clone(), e.generation, e.handover_from.clone()),
                )
            })
            .collect()
    };
    assert_eq!(strip(&adopted), strip(&second.table));
    assert!(adopted.generation >= second.table.generation);
    // A new term on the same reports moves nothing and bumps the generation.
    let out = schedule(Input {
        jobs: &jobs,
        nodes: &nodes,
        previous: &second.table,
        term: 9,
        now_ms: 5000,
        term_age_ms: 0,
        settings: &settings(),
        requests: &Requests::default(),
        last_auto_ms: None,
        upgrades: &crate::cluster::scheduler::GpuUpgrades::default(),
    });
    assert_eq!(strip(&out.table), strip(&second.table));
    assert!(out.table.version() > second.table.version());
}

#[test]
fn scheduling_5000_jobs_over_64_nodes_is_fast() {
    let nodes: Vec<NodeFacts> = (0..64)
        .map(|i| {
            let mut n = NodeFacts::up(&format!("n{i:02}"));
            n.capacity = [Some(64.0), Some(10_000.0), Some(10_000.0), Some(10_000.0)];
            n.tuners = (0..4).map(|t| format!("sat{t}")).collect();
            n
        })
        .collect();
    let groups: Vec<Vec<String>> = (0..4)
        .map(|g| {
            (0..64)
                .filter(|i| i % 4 == g || i % 3 == 0)
                .map(|i| format!("n{i:02}"))
                .collect()
        })
        .collect();
    let jobs: Vec<Job> = (0..5000)
        .map(|i| {
            let mut j = job(&format!("ingest:s{i:04}"), &[]);
            j.candidates.clone_from(&groups[i % 4]);
            j.priority = u32::try_from(i % 3).unwrap();
            j.demand.cpu = 0.2;
            j.demand.mbps_in = 4.0;
            if i % 10 == 0 {
                j.adapters = vec![format!("sat{}", i % 4)];
                j.exclusive = vec!["tuner".to_owned()];
            }
            if i % 7 == 0 {
                j.spread = Some(format!("dvr:{}", i / 2));
            }
            j
        })
        .collect();
    let started = std::time::Instant::now();
    let first = run(&jobs, &nodes, &Table::default(), 0);
    let fresh = started.elapsed();
    assert_eq!(
        first.table.entries.len(),
        5000,
        "{:?}",
        first.table.pending.values().next()
    );
    let started = std::time::Instant::now();
    let second = run(&jobs, &nodes, &first.table, 1000);
    let steady = started.elapsed();
    assert_eq!(second.table, first.table);
    // 50 ms is the bound for an optimised build; unoptimised test builds are ~10x slower.
    let limit = if cfg!(debug_assertions) { 1500 } else { 50 };
    assert!(
        fresh.as_millis() < limit && steady.as_millis() < limit,
        "fresh {fresh:?}, steady {steady:?}"
    );
}

// ---- properties ------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct World {
    nodes: Vec<NodeFacts>,
    jobs: Vec<Job>,
}

const ZONES: [&str; 2] = ["z0", "z1"];
const TUNERS: [&str; 3] = ["t0", "t1", "t2"];

fn arb_node(i: usize) -> impl Strategy<Value = NodeFacts> {
    (
        prop::option::weighted(0.8, 1.0..16.0_f64),
        prop::option::weighted(0.5, 10.0..200.0_f64),
        prop::collection::btree_set(0..TUNERS.len(), 0..=TUNERS.len()),
        prop::option::of(0..ZONES.len()),
    )
        .prop_map(move |(cpu, mbps, tuners, zone)| {
            let mut n = NodeFacts::up(&format!("n{i}"));
            n.capacity = [cpu, mbps, None, None];
            n.tuners = tuners.into_iter().map(|t| TUNERS[t].to_owned()).collect();
            n.zone = zone.map(|z| ZONES[z].to_owned());
            n
        })
}

fn arb_job(i: usize, nodes: usize) -> impl Strategy<Value = Job> {
    (
        prop::collection::btree_set(0..nodes, 0..=nodes),
        0..4_u32,
        0.1..4.0_f64,
        1.0..40.0_f64,
        prop::option::weighted(0.2, 0..TUNERS.len()),
        prop::option::weighted(0.15, 0..ZONES.len()),
        prop::bool::weighted(0.3),
        prop::option::weighted(0.3, 0..4_usize),
    )
        .prop_map(
            move |(members, priority, cpu, mbps, tuner, zone, excl, spread)| {
                let names: Vec<String> = members.into_iter().map(|m| format!("n{m}")).collect();
                let refs: Vec<&str> = names.iter().map(String::as_str).collect();
                let mut j = job(&format!("j{i:02}"), &refs);
                j.priority = priority;
                j.demand.cpu = cpu;
                j.demand.mbps_in = mbps;
                j.demand.mbps_out = mbps;
                j.adapters = tuner
                    .map(|t| vec![TUNERS[t].to_owned()])
                    .unwrap_or_default();
                j.zone = zone.map(|z| ZONES[z].to_owned());
                if excl {
                    j.exclusive = vec!["push".to_owned()];
                }
                j.spread = spread.map(|s| format!("dvr:{s}"));
                j
            },
        )
}

fn arb_world() -> impl Strategy<Value = World> {
    (1..7_usize, 0..30_usize).prop_flat_map(|(n, j)| {
        let nodes: Vec<_> = (0..n).map(arb_node).collect();
        let jobs: Vec<_> = (0..j).map(|i| arb_job(i, n)).collect();
        (nodes, jobs).prop_map(|(nodes, jobs)| World { nodes, jobs })
    })
}

/// What changes between two rounds: per node health and draining, and which jobs exist.
#[derive(Debug, Clone)]
struct Change {
    health: Vec<(u8, bool, u64)>,
    drop_jobs: BTreeSet<usize>,
}

fn arb_change() -> impl Strategy<Value = Change> {
    (
        prop::collection::vec((0..8_u8, prop::bool::weighted(0.15), 0..20_000_u64), 8),
        prop::collection::btree_set(0..30_usize, 0..4),
    )
        .prop_map(|(health, drop_jobs)| Change { health, drop_jobs })
}

fn apply(world: &World, change: &Change) -> World {
    let mut w = world.clone();
    for (i, n) in w.nodes.iter_mut().enumerate() {
        let (h, draining, seen) = change.health[i % change.health.len()];
        n.health = match h {
            0 => Health::Down,
            1 => Health::Suspect,
            2 => Health::Unreachable,
            _ => Health::Up,
        };
        n.draining = draining;
        n.seen_ms_ago = Some(if n.health.alive() {
            seen.min(3000)
        } else {
            seen
        });
    }
    w.jobs = w
        .jobs
        .iter()
        .enumerate()
        .filter(|(i, _)| !change.drop_jobs.contains(i))
        .map(|(_, j)| j.clone())
        .collect();
    w
}

/// The load the table puts on every node (handovers count on both sides).
fn loads(world: &World, table: &Table) -> BTreeMap<String, [f64; 4]> {
    let mut out: BTreeMap<String, [f64; 4]> = world
        .nodes
        .iter()
        .map(|n| (n.id.clone(), [0.0; 4]))
        .collect();
    for (id, e) in &table.entries {
        let job = world.jobs.iter().find(|j| j.id == *id).unwrap();
        for node in std::iter::once(&e.node).chain(e.handover_from.iter()) {
            let l = out.get_mut(node).unwrap();
            *l = capacity::add(*l, &job.demand);
        }
    }
    out
}

fn check_invariants(world: &World, out: &Output, settings: &Settings) -> Result<(), TestCaseError> {
    let table = &out.table;
    // Total: every job is assigned or pending, never both, and nothing else is listed.
    for j in &world.jobs {
        let assigned = table.entries.contains_key(&j.id);
        let pending = table.pending.contains_key(&j.id);
        prop_assert!(
            assigned ^ pending,
            "job {} assigned {assigned} pending {pending}",
            j.id
        );
    }
    prop_assert_eq!(table.entries.len() + table.pending.len(), world.jobs.len());
    let mut spread: BTreeSet<(String, String)> = BTreeSet::new();
    for (id, e) in &table.entries {
        let job = world.jobs.iter().find(|j| j.id == *id).unwrap();
        let node = world.nodes.iter().find(|n| n.id == e.node).unwrap();
        // Constraints always hold.
        prop_assert!(
            job.candidates.contains(&node.id),
            "{id} on non-member {}",
            node.id
        );
        prop_assert!(
            job.adapters.iter().all(|a| node.tuners.contains(a)),
            "{id} lacks adapter"
        );
        prop_assert!(
            job.zone
                .as_ref()
                .is_none_or(|z| node.zone.as_ref() == Some(z))
        );
        // Never on a dead node, except an exclusive job inside its fencing window.
        if !node.health.alive() {
            prop_assert!(job.is_exclusive(), "{id} stays on dead {}", node.id);
            prop_assert!(node.seen_ms_ago.unwrap_or(0) < settings.fence_ms);
        }
        // Exclusive jobs never run on two nodes.
        prop_assert!(!(job.is_exclusive() && e.handover_from.is_some()));
        prop_assert_eq!(e.exclusive, job.is_exclusive());
        if let Some(key) = &job.spread {
            prop_assert!(
                spread.insert((key.clone(), e.node.clone())),
                "replicas share {}",
                e.node
            );
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    #[test]
    fn fresh_placement_respects_capacity_and_constraints(world in arb_world()) {
        let s = settings();
        let out = run(&world.jobs, &world.nodes, &Table::default(), 0);
        check_invariants(&world, &out, &s)?;
        for n in &world.nodes {
            let load = loads(&world, &out.table)[&n.id];
            prop_assert!(capacity::fits(&n.capacity, &[0.0; 4], &Demand {
                cpu: load[0], mbps_in: load[1], mbps_out: load[2], dvr_gb: load[3],
            }), "{} over capacity: {:?} > {:?}", n.id, load, n.capacity);
        }
        // A job that waits for room has no member with room for it.
        for (id, p) in &out.table.pending {
            if p.code == PendingCode::NoCapacity {
                let job = world.jobs.iter().find(|j| j.id == *id).unwrap();
                for n in world.nodes.iter().filter(|n| job.candidates.contains(&n.id)) {
                    let load = loads(&world, &out.table)[&n.id];
                    let eligible = job.adapters.iter().all(|a| n.tuners.contains(a))
                        && job.zone.as_ref().is_none_or(|z| n.zone.as_ref() == Some(z))
                        && job.spread.as_ref().is_none_or(|k| {
                            !out.table.entries.iter().any(|(oid, e)| {
                                e.node == n.id
                                    && world.jobs.iter().any(|o| o.id == *oid && o.spread.as_ref() == Some(k))
                            })
                        });
                    prop_assert!(!eligible || !capacity::fits(&n.capacity, &load, &job.demand),
                        "{id} waits for room but {} has it", n.id);
                }
            }
        }
    }

    #[test]
    fn a_later_round_is_sticky_total_and_deterministic(world in arb_world(), change in arb_change()) {
        let s = settings();
        let first = run(&world.jobs, &world.nodes, &Table::default(), 0);
        let mut later = apply(&world, &change);
        report(&mut later.nodes, &first.table);
        let out = run(&later.jobs, &later.nodes, &first.table, 60_000);
        check_invariants(&later, &out, &s)?;
        // Stickiness: a job whose node still answers and is valid stays, with its generation.
        for j in &later.jobs {
            let Some(prev) = first.table.entries.get(&j.id) else { continue };
            let node = later.nodes.iter().find(|n| n.id == prev.node).unwrap();
            if node.health.alive() && !node.draining {
                let now = out.table.entries.get(&j.id);
                prop_assert_eq!(now.map(|e| (&e.node, e.generation)), Some((&prev.node, prev.generation)),
                    "{} moved without cause", j.id);
            }
        }
        // Capacity: nodes with room before still have it, handovers included.
        for n in &later.nodes {
            let before = loads(&world, &first.table)[&n.id];
            let after = loads(&later, &out.table)[&n.id];
            let ok = |l: [f64; 4]| capacity::fits(&n.capacity, &[0.0; 4], &Demand {
                cpu: l[0], mbps_in: l[1], mbps_out: l[2], dvr_gb: l[3],
            });
            if ok(before) {
                prop_assert!(ok(after), "{} over capacity: {:?} > {:?}", n.id, after, n.capacity);
            }
        }
        // Deterministic, whatever the order of the inputs.
        let again = run(&later.jobs, &later.nodes, &first.table, 60_000);
        prop_assert_eq!(&again, &out);
        let mut nodes = later.nodes.clone();
        nodes.reverse();
        let mut jobs = later.jobs.clone();
        jobs.reverse();
        let shuffled = run(&jobs, &nodes, &first.table, 60_000);
        prop_assert_eq!(&shuffled, &out);
        // A fixpoint: the same facts once more change nothing (no flapping). A drain moves
        // one job per round, so only without draining nodes.
        if later.nodes.iter().any(|n| n.draining) {
            return Ok(());
        }
        let mut settled = later.clone();
        report(&mut settled.nodes, &out.table);
        for n in &mut settled.nodes {
            for r in n.jobs.values_mut() { r.state = JobState::Running; }
        }
        let next = run(&settled.jobs, &settled.nodes, &out.table, 61_000);
        let next2 = run(&settled.jobs, &settled.nodes, &next.table, 62_000);
        prop_assert_eq!(&next2.table.entries, &next.table.entries);
    }

    #[test]
    fn adoption_after_a_controller_change_equals_the_previous_table(world in arb_world()) {
        let first = run(&world.jobs, &world.nodes, &Table::default(), 0);
        let mut nodes = world.nodes.clone();
        report(&mut nodes, &first.table);
        let out = schedule(Input {
            jobs: &world.jobs,
            nodes: &nodes,
            previous: &Table::default(),
            term: 7,
            now_ms: 50_000,
            term_age_ms: 0,
            settings: &settings(),
            requests: &Requests::default(),
            last_auto_ms: None,
            upgrades: &crate::cluster::scheduler::GpuUpgrades::default(),
        });
        let strip = |t: &Table| -> BTreeMap<String, (String, u64)> {
            t.entries.iter().map(|(k, e)| (k.clone(), (e.node.clone(), e.generation))).collect()
        };
        prop_assert_eq!(strip(&out.table), strip(&first.table));
        prop_assert!(out.table.version() > first.table.version());
        prop_assert!(out.moves.iter().all(|m| m.from.is_none()), "{:?}", out.moves);
    }

    #[test]
    fn utilisation_never_rises_on_the_hottest_node_by_rebalancing(world in arb_world()) {
        let first = run(&world.jobs, &world.nodes, &Table::default(), 0);
        let mut nodes = world.nodes.clone();
        report(&mut nodes, &first.table);
        let out = run_with(&world.jobs, &nodes, &first.table, 1000,
            &Requests { moves: Vec::new(), rebalance: true }, &settings());
        check_invariants(&world, &out, &settings())?;
        prop_assert!(out.moves.iter().all(|m| m.cause == MoveCause::Rebalance), "{:?}", out.moves);
        // Planned loads (once the handovers finished).
        let mut done = out.table;
        for e in done.entries.values_mut() { e.handover_from = None; }
        let hottest = |t: &Table| world.nodes.iter()
            .map(|n| utilisation(&n.capacity, &loads(&world, t)[&n.id]))
            .fold(0.0_f64, f64::max);
        prop_assert!(hottest(&done) <= hottest(&first.table) + 1e-9);
    }
}

#[test]
fn a_fenced_exclusive_job_returns_to_its_node_once_no_unknown_node_can_run_it() {
    let mut a = NodeFacts::up("a");
    a.jobs.insert(
        "tv".to_owned(),
        Reported {
            generation: 4,
            state: JobState::Fenced,
            handover: false,
            mbps: None,
        },
    );
    a.table = (3, 4);
    // c has not reported in this term: it might run what an earlier controller gave it.
    let mut c = NodeFacts::up("c");
    c.health = Health::Down;
    c.seen_ms_ago = None;
    // b already applied a table of this term: its report counts.
    let mut b = NodeFacts::up("b");
    b.table = (5, 5);
    let nodes = [a, b, c];
    let jobs = [exclusive(job("tv", &["a", "b"]))];
    let adopted = adopt(&nodes, &jobs, 5, 0);
    assert!(adopted.entries.is_empty());
    assert_eq!(adopted.pending["tv"].target.as_deref(), Some("a"));
    let s = settings();
    let round = |previous: &Table, age: u64| {
        schedule(Input {
            jobs: &jobs,
            nodes: &nodes,
            previous,
            term: 5,
            now_ms: age,
            term_age_ms: age,
            settings: &s,
            requests: &Requests::default(),
            last_auto_ms: None,
            upgrades: &crate::cluster::scheduler::GpuUpgrades::default(),
        })
    };
    let first = round(&Table::default(), 0);
    let p = &first.table.pending["tv"];
    assert_eq!(
        (p.code, p.node.as_deref(), p.target.as_deref()),
        (PendingCode::Fencing, Some("c"), Some("a"))
    );
    let later = round(&first.table, s.fence_ms);
    assert_eq!(later.table.entries["tv"].node, "a");
    assert!(later.table.entries["tv"].generation > 4);
    assert!(later.moves.is_empty(), "back on its own node: not a move");
}

#[test]
fn early_in_a_term_only_reports_from_a_table_of_this_term_count() {
    // b reported during the term, but from a table of an earlier term: in the first
    // fence_ms it could still be running what the old controller gave it.
    let mut b = NodeFacts::up("b");
    b.table = (4, 9);
    let nodes = [NodeFacts::up("a"), b];
    let jobs = [exclusive(job("tv", &["a"]))];
    let s = settings();
    let round = |age: u64| {
        schedule(Input {
            jobs: &jobs,
            nodes: &nodes,
            previous: &Table::default(),
            term: 5,
            now_ms: age,
            term_age_ms: age,
            settings: &s,
            requests: &Requests::default(),
            last_auto_ms: None,
            upgrades: &crate::cluster::scheduler::GpuUpgrades::default(),
        })
    };
    let early = round(1000);
    assert_eq!(early.table.pending["tv"].code, PendingCode::Fencing);
    assert_eq!(early.table.pending["tv"].node.as_deref(), Some("b"));
    let later = round(s.fence_ms);
    assert_eq!(later.table.entries["tv"].node, "a");
}

#[test]
fn a_node_removed_from_the_cluster_keeps_its_exclusive_job_fenced() {
    let mut nodes = vec![NodeFacts::up("a"), NodeFacts::up("b")];
    let jobs = [exclusive(job("tv", &["a", "b"]))];
    let first = run(&jobs, &nodes, &Table::default(), 0);
    assert_eq!(node_of(&first, "tv"), Some("a"));
    nodes.remove(0);
    let s = settings();
    let second = run(&jobs, &nodes, &first.table, 1000);
    let p = &second.table.pending["tv"];
    assert_eq!(
        (p.code, p.node.as_deref()),
        (PendingCode::Fencing, Some("a"))
    );
    let third = run(&jobs, &nodes, &second.table, 1000 + s.fence_ms - 1);
    assert!(third.table.entries.is_empty());
    let fourth = run(&jobs, &nodes, &third.table, 1000 + s.fence_ms);
    assert_eq!(node_of(&fourth, "tv"), Some("b"));
}

#[test]
fn a_job_that_becomes_exclusive_mid_handover_stops_on_the_new_side() {
    let mut nodes = vec![NodeFacts::up("a"), NodeFacts::up("b")];
    let shared = [job("tv", &["a", "b"])];
    let first = run(&shared, &nodes, &Table::default(), 0);
    assert_eq!(node_of(&first, "tv"), Some("a"));
    report(&mut nodes, &first.table);
    nodes[0].draining = true;
    let second = run(&shared, &nodes, &first.table, 1000);
    assert_eq!(
        second.table.entries["tv"].handover_from.as_deref(),
        Some("a")
    );
    report(&mut nodes, &second.table);
    nodes[0].draining = false;
    let excl = [exclusive(job("tv", &["a", "b"]))];
    let third = run(&excl, &nodes, &second.table, 2000);
    assert!(third.table.entries.is_empty());
    let p = &third.table.pending["tv"];
    assert_eq!(
        (p.code, p.node.as_deref(), p.target.as_deref()),
        (PendingCode::Stopping, Some("b"), Some("a"))
    );
    // b applied the table and stopped it: back on a.
    report(&mut nodes, &third.table);
    let fourth = run(&excl, &nodes, &third.table, 3000);
    assert_eq!(node_of(&fourth, "tv"), Some("a"));
}

#[test]
fn an_answering_node_that_keeps_an_exclusive_job_fenced_loses_it() {
    let mut nodes = vec![NodeFacts::up("a"), NodeFacts::up("b")];
    let jobs = [exclusive(job("tv", &["a", "b"]))];
    let first = run(&jobs, &nodes, &Table::default(), 0);
    report(&mut nodes, &first.table);
    // a answers the polls but does not hear the controller (one-way partition).
    nodes[0].jobs.get_mut("tv").unwrap().state = JobState::Fenced;
    let s = settings();
    let second = run(&jobs, &nodes, &first.table, 1000);
    assert_eq!(second.table.entries["tv"].fenced_since_ms, Some(1000));
    let third = run(&jobs, &nodes, &second.table, 1000 + s.fence_ms - 1);
    assert_eq!(node_of(&third, "tv"), Some("a"));
    // The fenced report may be stale: the job waits on a for another fence before it moves.
    let t = 1000 + s.fence_ms;
    let fourth = run(&jobs, &nodes, &third.table, t);
    assert!(fourth.table.entries.is_empty());
    let p = &fourth.table.pending["tv"];
    assert_eq!(
        (p.code, p.node.as_deref()),
        (PendingCode::Fencing, Some("a"))
    );
    let fifth = run(&jobs, &nodes, &fourth.table, t + s.fence_ms - 1);
    assert!(fifth.table.entries.is_empty());
    let sixth = run(&jobs, &nodes, &fifth.table, t + s.fence_ms);
    // Not back to a, which keeps it fenced.
    assert_eq!(node_of(&sixth, "tv"), Some("b"));
    assert_eq!(sixth.moves[0].cause, MoveCause::Failover);
}

#[test]
fn a_lagging_node_blocks_a_stopping_job_for_one_fence_only() {
    // tv leaves a (it left the group); a answers but never applies the new table (its
    // fetches fail), and reports nothing: after a fence from the start of the wait it
    // cannot run the job any more.
    let mut nodes = vec![NodeFacts::up("a"), NodeFacts::up("b")];
    let first = run(
        &[exclusive(job("tv", &["a", "b"]))],
        &nodes,
        &Table::default(),
        0,
    );
    report(&mut nodes, &first.table);
    let moved = [exclusive(job("tv", &["b"]))];
    let second = run(&moved, &nodes, &first.table, 1000);
    assert_eq!(second.table.pending["tv"].code, PendingCode::Stopping);
    nodes[0].jobs.clear();
    let s = settings();
    let third = run(&moved, &nodes, &second.table, 1000 + s.fence_ms - 1);
    assert_eq!(third.table.pending["tv"].code, PendingCode::Stopping);
    let fourth = run(&moved, &nodes, &third.table, 1000 + s.fence_ms);
    assert_eq!(node_of(&fourth, "tv"), Some("b"));
}

#[test]
fn early_in_a_term_every_new_exclusive_placement_waits_a_fence() {
    // A node removed from cluster.nodes is invisible to a new controller.
    let mut a = NodeFacts::up("a");
    a.table = (5, 1);
    let nodes = [a];
    let jobs = [exclusive(job("tv", &["a"])), job("web", &["a"])];
    let s = settings();
    let round = |age: u64| {
        schedule(Input {
            jobs: &jobs,
            nodes: &nodes,
            previous: &Table::default(),
            term: 5,
            now_ms: age,
            term_age_ms: age,
            settings: &s,
            requests: &Requests::default(),
            last_auto_ms: None,
            upgrades: &crate::cluster::scheduler::GpuUpgrades::default(),
        })
    };
    let early = round(s.fence_ms - 1);
    assert_eq!(early.table.pending["tv"].code, PendingCode::Fencing);
    assert_eq!(early.table.pending["tv"].node, None);
    assert_eq!(node_of(&early, "web"), Some("a"));
    assert_eq!(node_of(&round(s.fence_ms), "tv"), Some("a"));
}

#[test]
fn a_waiting_exclusive_job_keeps_its_room() {
    // tv waits for a to stop it; b (its target) must not be filled meanwhile.
    let mut nodes = vec![capped("a", 1.0), capped("b", 1.0)];
    let tv = exclusive(job("tv", &["a", "b"]));
    let first = run(std::slice::from_ref(&tv), &nodes, &Table::default(), 0);
    report(&mut nodes, &first.table);
    let tv_b = exclusive(job("tv", &["b"]));
    let web = job("web", &["b"]);
    let second = run(&[tv_b, web], &nodes, &first.table, 1000);
    assert_eq!(second.table.pending["tv"].code, PendingCode::Stopping);
    assert_eq!(second.table.pending["web"].code, PendingCode::NoCapacity);
}

#[test]
fn a_new_pending_message_does_not_bump_the_generation() {
    let mut a = capped("a", 1.0);
    a.health = Health::Down;
    let nodes = [a];
    let jobs = [job("j", &["a"])];
    let first = run(&jobs, &nodes, &Table::default(), 0);
    let mut previous = first.table.clone();
    previous.pending.get_mut("j").unwrap().message = "something else".to_owned();
    let second = run(&jobs, &nodes, &previous, 1000);
    assert_eq!(second.table.generation, first.table.generation);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn jobs_that_become_exclusive_mid_handover_never_run_twice(
        world in arb_world(),
        drained in 0..7_usize,
        flip in prop::collection::btree_set(0..30_usize, 1..10),
    ) {
        let s = settings();
        let mut nodes = world.nodes.clone();
        let shared: Vec<Job> = world.jobs.iter().cloned().map(|mut j| { j.exclusive.clear(); j }).collect();
        let first = run(&shared, &nodes, &Table::default(), 0);
        report(&mut nodes, &first.table);
        let d = drained % nodes.len();
        nodes[d].draining = true;
        let second = run(&shared, &nodes, &first.table, 1000);
        report(&mut nodes, &second.table);
        nodes[d].draining = false;
        let flipped: Vec<Job> = shared.iter().enumerate().map(|(i, j)| {
            let mut j = j.clone();
            if flip.contains(&i) { j.exclusive = vec!["push".to_owned()]; }
            j
        }).collect();
        let w = World { nodes: nodes.clone(), jobs: flipped.clone() };
        let third = run(&flipped, &nodes, &second.table, 2000);
        check_invariants(&w, &third, &s)?;
        for (id, e) in &second.table.entries {
            let Some(old) = &e.handover_from else { continue };
            if !flipped.iter().any(|j| j.id == *id && j.is_exclusive()) { continue }
            // The new side still runs it: nobody else may get it.
            prop_assert!(!third.table.entries.contains_key(id), "{id} placed while {} runs it", e.node);
            let p = &third.table.pending[id];
            prop_assert_eq!(p.code, PendingCode::Stopping);
            prop_assert_eq!(p.node.as_deref(), Some(e.node.as_str()));
            let _ = old;
        }
    }
}

#[test]
fn a_job_its_node_cannot_run_goes_elsewhere() {
    // Task 15.7: the node reports the job `failed` (an adapter without its device).
    let mut nodes = vec![NodeFacts::up("a"), NodeFacts::up("b")];
    let jobs = [job("web", &["a", "b"])];
    let first = run(&jobs, &nodes, &Table::default(), 0);
    let at = node_of(&first, "web").unwrap().to_owned();
    report(&mut nodes, &first.table);
    let i = usize::from(at == "b");
    nodes[i].jobs.get_mut("web").unwrap().state = JobState::Failed;
    let second = run(&jobs, &nodes, &first.table, 1000);
    assert_ne!(node_of(&second, "web"), Some(at.as_str()));
    assert!(node_of(&second, "web").is_some());
    // An exclusive one waits until the node stopped reporting it.
    let jobs = [exclusive(job("tv", &["a", "b"]))];
    let mut nodes = vec![NodeFacts::up("a"), NodeFacts::up("b")];
    let first = run(&jobs, &nodes, &Table::default(), 0);
    let at = node_of(&first, "tv").unwrap().to_owned();
    report(&mut nodes, &first.table);
    let i = usize::from(at == "b");
    nodes[i].jobs.get_mut("tv").unwrap().state = JobState::Failed;
    let s = settings();
    let second = run(&jobs, &nodes, &first.table, s.fence_ms + 1000);
    assert!(second.table.entries.is_empty());
    assert_eq!(second.table.pending["tv"].code, PendingCode::Stopping);
    // It applied the table: it reports the job only as one it cannot run.
    nodes[i].jobs.get_mut("tv").unwrap().generation = 0;
    nodes[i].table = second.table.version();
    let third = run(&jobs, &nodes, &second.table, s.fence_ms + 2000);
    assert_ne!(node_of(&third, "tv"), Some(at.as_str()));
    assert!(node_of(&third, "tv").is_some());
}

#[test]
fn a_tuner_job_of_a_silent_node_waits_the_longer_fence() {
    // Task 15.7: a tuner or Simulcrypt job is released by stopping its stream (and its
    // source lingers), so it gets SLOW_STOP_MS more than a gated push job.
    let s = settings();
    let mut tuner = job("dvb", &["a", "b"]);
    tuner.exclusive = vec!["tuner".to_owned()];
    tuner.slow_stop = true;
    assert!(tuner.stops_slowly());
    let jobs = [tuner, exclusive(job("tv", &["a", "b"]))];
    let mut nodes = vec![NodeFacts::up("a"), NodeFacts::up("b")];
    let mut first = run(&jobs, &nodes, &Table::default(), 0);
    for e in first.table.entries.values_mut() {
        e.node = "a".to_owned();
    }
    report(&mut nodes, &first.table);
    nodes[0].health = Health::Down;
    nodes[0].seen_ms_ago = Some(0);
    let later = |ms: u64, nodes: &mut Vec<NodeFacts>| {
        nodes[0].seen_ms_ago = Some(ms);
        run(&jobs, nodes, &first.table, 100_000 + ms)
    };
    let at_fence = later(s.fence_ms + 1, &mut nodes);
    assert_eq!(node_of(&at_fence, "tv"), Some("b"));
    assert_eq!(
        node_of(&at_fence, "dvb"),
        Some("a"),
        "the tuner job still waits"
    );
    let after = later(s.fence_ms + SLOW_STOP_MS + 1, &mut nodes);
    assert_eq!(node_of(&after, "dvb"), Some("b"));
}

/// A DVR job never lands on a node whose DVR policy does not record its stream (AD-N11): the
/// node is refused outright, with its reason in the pending message when nobody else can take
/// the job.
#[test]
fn a_dvr_job_never_lands_on_a_node_whose_policy_does_not_record_the_stream() {
    let config = |policy_b: &str| -> gammity_config::Config {
        serde_json::from_str(&format!(
            r#"{{ "version": 1,
              "streams": [ {{ "id": "tv", "category": "tv",
                "inputs": [ {{ "id": "i", "type": "udp", "address": "239.255.0.1" }} ],
                "dvr": {{ "retention_h": 2 }},
                "placement": {{ "ingest": "in", "dvr": {{ "group": "rec", "replicas": 2 }} }} }} ],
              "cluster": {{ "id": "a", "secret": "0123456789abcdef0123456789abcdef", "allow_plaintext": true,
                "nodes": [ {{ "id": "a", "url": "http://127.0.0.1:1", "roles": ["ingest", "dvr"] }},
                           {{ "id": "b", "url": "http://127.0.0.1:2", "roles": ["ingest", "dvr"], "dvr": {policy_b} }},
                           {{ "id": "c", "url": "http://127.0.0.1:3", "roles": ["ingest", "dvr"] }} ],
                "groups": [ {{ "id": "in", "nodes": ["a"], "roles": ["ingest"] }},
                            {{ "id": "rec", "nodes": ["a", "b", "c"], "roles": ["dvr"] }} ] }} }}"#
        ))
        .unwrap()
    };
    let nodes = [capped("a", 8.0), capped("b", 64.0), capped("c", 8.0)];
    // Without a policy b (most room) takes a replica.
    let jobs = crate::cluster::jobs::extract(&config("null"));
    let out = run(&jobs, &nodes, &Table::default(), 0);
    assert!(
        ["dvr:tv#1", "dvr:tv#2"]
            .iter()
            .any(|j| node_of(&out, j) == Some("b"))
    );
    // b records only tagged channels: the replicas go to a and c, never b.
    let jobs = crate::cluster::jobs::extract(&config(r#"{ "record": { "tags": ["important"] } }"#));
    let dvr = jobs.iter().find(|j| j.id == "dvr:tv#1").unwrap();
    assert!(dvr.refused.contains_key("b"), "{:?}", dvr.refused);
    let ingest = jobs.iter().find(|j| j.id == "ingest:tv").unwrap();
    assert!(ingest.refused.is_empty(), "only DVR jobs are refused");
    let out = run(&jobs, &nodes, &Table::default(), 0);
    let placed: BTreeSet<_> = ["dvr:tv#1", "dvr:tv#2"]
        .iter()
        .filter_map(|j| node_of(&out, j))
        .collect();
    assert_eq!(placed, BTreeSet::from(["a", "c"]));
    // A replica already on b moves off when the policy arrives.
    let before = run(
        &crate::cluster::jobs::extract(&config("null")),
        &nodes,
        &Table::default(),
        0,
    );
    let out = run(&jobs, &nodes, &before.table, 1000);
    assert!(
        ["dvr:tv#1", "dvr:tv#2"]
            .iter()
            .all(|j| node_of(&out, j) != Some("b")),
        "{:?}",
        out.table.entries
    );
    // With c down, the second replica waits, and the pending message names b's policy.
    let mut down = capped("c", 8.0);
    down.health = Health::Down;
    let nodes = [capped("a", 8.0), capped("b", 64.0), down];
    let out = run(&jobs, &nodes, &Table::default(), 0);
    let pending: Vec<_> = out
        .table
        .pending
        .iter()
        .filter(|(id, _)| id.starts_with("dvr:"))
        .collect();
    assert_eq!(pending.len(), 1, "{:?}", out.table.pending);
    let p = pending[0].1;
    assert_eq!(p.code, PendingCode::NoCandidates);
    assert!(
        p.message
            .contains("b: its DVR policy does not record this stream"),
        "{}",
        p.message
    );
    assert!(
        out.table
            .entries
            .iter()
            .all(|(id, e)| !id.starts_with("dvr:") || e.node != "b")
    );
}
