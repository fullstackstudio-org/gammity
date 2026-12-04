//! The scheduler and transcode ladders (task 15.8) with fake node reports: GPU sessions are
//! respected across nodes, capabilities are constraints, the CPU is a last resort, what a
//! running ladder holds replaces the estimate, a degraded GPU moves a ladder once, a ladder
//! that moved does not move back within the hold, and a ladder that runs on the CPU moves once
//! to a GPU node that has had room for it (rule 5c).

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use gammity_config::model::{HwKind, OnFull, VideoCodec};

use super::*;
use crate::cluster::capacity::{JobUsage, Reported};
use crate::cluster::jobs::JobKind;
use crate::cluster::ladder::tests::{gpu, ladder, node};

const MINUTE: u64 = 60_000;

fn settings() -> Settings {
    Settings::for_lease(3000, RebalanceMode::Manual)
}

/// A transcode job over the nodes `group`.
fn tc(id: &str, group: &[&str], t: TranscodeDemand) -> Job {
    let mut j = crate::cluster::scheduler::tests::job(&format!("transcode:{id}"), group);
    j.kind = JobKind::Transcode;
    j.subject = id.to_owned();
    j.demand.cpu = 2.0;
    j.demand.mbps_in = 8.0;
    j.demand.mbps_out = 8.0;
    j.transcode = Some(t);
    j
}

/// A node with `gpus` GPUs of `sessions` sessions each (and the software encoders).
fn gpu_node(id: &str, gpus: u32, sessions: u32) -> NodeFacts {
    let mut n = NodeFacts::up(id);
    n.capacity = [Some(32.0), None, None, None];
    n.transcode = Some(node((0..gpus).map(|i| gpu(i, sessions)).collect()));
    n
}

/// A node without GPUs that can encode in software.
fn cpu_node(id: &str, cores: f64) -> NodeFacts {
    let mut n = NodeFacts::up(id);
    n.capacity = [Some(cores), None, None, None];
    n.transcode = Some(node(Vec::new()));
    n
}

fn run(jobs: &[Job], nodes: &[NodeFacts], previous: &Table, now_ms: u64) -> Output {
    schedule(Input {
        jobs,
        nodes,
        previous,
        term: previous.term.max(1),
        now_ms,
        term_age_ms: 10_000_000,
        settings: &settings(),
        requests: &Requests::default(),
        last_auto_ms: None,
        upgrades: &crate::cluster::scheduler::GpuUpgrades::default(),
    })
}

fn node_of<'a>(out: &'a Output, job: &str) -> Option<&'a str> {
    out.table.entries.get(job).map(|e| e.node.as_str())
}

/// The reports nodes send after applying `table`, with what each running ladder holds as the
/// scheduler planned it (`usage` overrides per job).
fn report(nodes: &mut [NodeFacts], table: &Table, usage: &BTreeMap<String, JobUsage>) {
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
        if let Some(nt) = n.transcode.as_mut() {
            nt.jobs = n
                .jobs
                .keys()
                .filter_map(|id| Some((id.clone(), usage.get(id)?.clone())))
                .collect();
        }
    }
}

#[test]
fn gpu_sessions_are_respected_across_nodes_and_the_cpu_comes_last() {
    // Two nodes with one GPU of 6 sessions each: a ladder of two renditions takes three
    // (decode and two encodes), so each GPU holds two ladders.
    let nodes = [gpu_node("a", 1, 6), gpu_node("b", 1, 6)];
    let jobs: Vec<Job> = (0..5)
        .map(|i| {
            tc(
                &format!("l{i}"),
                &["a", "b"],
                ladder(2, HwKind::Nvenc, OnFull::Fail),
            )
        })
        .collect();
    let out = run(&jobs, &nodes, &Table::default(), 0);
    let on = |n: &str| out.table.entries.values().filter(|e| e.node == n).count();
    // Four fit (two per GPU); the fifth has no room and `on_full: fail` forbids the CPU.
    assert_eq!((on("a"), on("b")), (2, 2));
    let pending = &out.table.pending["transcode:l4"];
    assert_eq!(pending.code, PendingCode::NoCapacity);
    assert!(pending.message.contains("on_full"), "{}", pending.message);

    // With `on_full: cpu` the fifth runs on the CPU of a node: nothing else had room.
    let mut jobs = jobs;
    jobs[4] = tc("l4", &["a", "b"], ladder(2, HwKind::Nvenc, OnFull::Cpu));
    let out = run(&jobs, &nodes, &Table::default(), 0);
    assert!(out.table.pending.is_empty());
    assert_eq!(on_of(&out, "a") + on_of(&out, "b"), 5);
}

fn on_of(out: &Output, node: &str) -> usize {
    out.table
        .entries
        .values()
        .filter(|e| e.node == node)
        .count()
}

#[test]
fn a_gpu_that_fits_wins_over_a_cpu_node_with_more_room() {
    let nodes = [gpu_node("gpu", 1, 6), cpu_node("cpu", 64.0)];
    let jobs = [tc(
        "l",
        &["gpu", "cpu"],
        ladder(2, HwKind::Auto, OnFull::Cpu),
    )];
    let out = run(&jobs, &nodes, &Table::default(), 0);
    assert_eq!(node_of(&out, "transcode:l"), Some("gpu"));

    // The GPU is taken by something else (not a placed job): the CPU node is the last
    // resort and gets the ladder.
    let mut busy = gpu_node("gpu", 1, 6);
    busy.transcode.as_mut().unwrap().gpus[0].sessions = 6;
    let out = run(&jobs, &[busy, cpu_node("cpu", 64.0)], &Table::default(), 0);
    assert_eq!(node_of(&out, "transcode:l"), Some("cpu"));
}

#[test]
fn a_partial_fit_is_taken_only_when_no_node_fits_the_whole_ladder() {
    // `a` has room for decode plus two renditions, `b` for the whole ladder of four.
    let nodes = [gpu_node("a", 1, 3), gpu_node("b", 1, 6)];
    let jobs = [tc("l", &["a", "b"], ladder(4, HwKind::Nvenc, OnFull::Cpu))];
    let out = run(&jobs, &nodes, &Table::default(), 0);
    assert_eq!(node_of(&out, "transcode:l"), Some("b"));
    // Only `a`: two renditions go to the CPU.
    let out = run(&jobs, &nodes[..1], &Table::default(), 0);
    assert_eq!(node_of(&out, "transcode:l"), Some("a"));
}

#[test]
fn a_ladder_never_lands_on_a_node_without_its_encoder() {
    let mut hevc = ladder(2, HwKind::Nvenc, OnFull::Cpu);
    for r in &mut hevc.renditions {
        r.codec = Some(VideoCodec::Hevc);
    }
    let jobs = [tc("l", &["a", "b"], hevc)];
    let mut a = gpu_node("a", 1, 8);
    a.transcode.as_mut().unwrap().gpus[0]
        .encoders
        .remove("hevc_nvenc");
    // `b` has hevc_nvenc but little CPU headroom: it still is the only node that may run it.
    let mut b = gpu_node("b", 1, 8);
    b.capacity = [Some(4.0), None, None, None];
    let out = run(&jobs, &[a.clone(), b], &Table::default(), 0);
    assert_eq!(node_of(&out, "transcode:l"), Some("b"));

    // With only `a` it waits and says what is missing.
    let out = run(
        &jobs,
        &[a.clone(), cpu_node("b", 8.0)],
        &Table::default(),
        0,
    );
    let p = &out.table.pending["transcode:l"];
    assert_eq!(p.code, PendingCode::NoCandidates);
    assert!(p.message.contains("hevc_nvenc"), "{}", p.message);
    assert!(
        p.message.contains("a:") && p.message.contains("b:"),
        "{}",
        p.message
    );

    // A node that loses the encoder loses the ladder (the capability set is checked every
    // round, not only at placement).
    let mut b = gpu_node("b", 1, 8);
    let placed = run(&jobs, &[a.clone(), b.clone()], &Table::default(), 0);
    assert_eq!(node_of(&placed, "transcode:l"), Some("b"));
    b.transcode.as_mut().unwrap().gpus[0]
        .encoders
        .remove("hevc_nvenc");
    let mut c = gpu_node("c", 1, 8);
    c.transcode.as_mut().unwrap().jobs.clear();
    let jobs = [tc(
        "l",
        &["a", "b", "c"],
        jobs[0].transcode.clone().unwrap(),
    )];
    let mut nodes = [a, b, c];
    report(&mut nodes, &placed.table, &BTreeMap::new());
    let out = run(&jobs, &nodes, &placed.table, MINUTE);
    assert_eq!(node_of(&out, "transcode:l"), Some("c"));
    assert_eq!(out.moves[0].cause, MoveCause::Invalid);
}

#[test]
fn the_filters_of_a_ladder_are_constraints_too() {
    let mut t = ladder(1, HwKind::None, OnFull::Cpu);
    t.filters.push("drawtext".to_owned());
    let jobs = [tc("l", &["a", "b"], t)];
    let mut b = cpu_node("b", 8.0);
    b.transcode
        .as_mut()
        .unwrap()
        .filters
        .insert("drawtext".to_owned());
    let out = run(&jobs, &[cpu_node("a", 64.0), b], &Table::default(), 0);
    assert_eq!(node_of(&out, "transcode:l"), Some("b"));
}

#[test]
fn a_dead_node_moves_its_ladder_to_the_other_node() {
    let mut nodes = [gpu_node("a", 1, 6), gpu_node("b", 1, 6)];
    let jobs = [tc("l", &["a", "b"], ladder(2, HwKind::Nvenc, OnFull::Cpu))];
    let placed = run(&jobs, &nodes, &Table::default(), 0);
    let first = node_of(&placed, "transcode:l").unwrap().to_owned();
    report(&mut nodes, &placed.table, &BTreeMap::new());
    let victim = nodes.iter_mut().find(|n| n.id == first).unwrap();
    victim.health = Health::Down;
    victim.seen_ms_ago = Some(60_000);
    let out = run(&jobs, &nodes, &placed.table, MINUTE);
    let second = node_of(&out, "transcode:l").unwrap();
    assert_ne!(second, first);
    assert_eq!(out.moves[0].cause, MoveCause::Failover);
}

#[test]
fn what_a_running_ladder_holds_replaces_the_estimate() {
    // One GPU with 4 sessions. The estimate of a ladder of two renditions is 3 sessions, so
    // two ladders would not fit; the first ladder really holds 1 session (its renditions run
    // on the CPU for the moment).
    let mut nodes = [gpu_node("a", 1, 4)];
    let first = tc("x", &["a"], ladder(2, HwKind::Nvenc, OnFull::Cpu));
    let second = tc("y", &["a"], ladder(2, HwKind::Nvenc, OnFull::Fail));
    let jobs = [first.clone()];
    let placed = run(&jobs, &nodes, &Table::default(), 0);
    assert_eq!(node_of(&placed, "transcode:x"), Some("a"));
    // By the estimate the second ladder (`fail`) has no room.
    let both = [first, second];
    let by_estimate = run(&both, &nodes, &placed.table, MINUTE);
    assert!(by_estimate.table.pending.contains_key("transcode:y"));
    // The node reports what x holds.
    let mut usage = BTreeMap::new();
    usage.insert(
        "transcode:x".to_owned(),
        JobUsage {
            gpu: vec![("nvidia:0".to_owned(), 1, 300)],
            cpu_cores: Some(2.5),
            gpu_degraded: false,
            software: false,
        },
    );
    nodes[0].transcode.as_mut().unwrap().gpus[0].sessions = 1;
    nodes[0].transcode.as_mut().unwrap().gpus[0].memory_used_mb = 300;
    report(&mut nodes, &placed.table, &usage);
    let measured = run(&both, &nodes, &placed.table, 2 * MINUTE);
    assert_eq!(node_of(&measured, "transcode:y"), Some("a"));
    assert!(measured.table.pending.is_empty());
}

fn degraded_usage(job: &str) -> BTreeMap<String, JobUsage> {
    BTreeMap::from([(
        job.to_owned(),
        JobUsage {
            gpu: Vec::new(),
            cpu_cores: Some(6.0),
            gpu_degraded: true,
            software: true,
        },
    )])
}

#[test]
fn a_degraded_gpu_moves_the_ladder_once_and_it_does_not_hop_back_within_the_hold() {
    let jobs = [tc("l", &["a", "b"], ladder(2, HwKind::Nvenc, OnFull::Cpu))];
    let mut nodes = [gpu_node("a", 1, 6), gpu_node("b", 1, 6)];
    let t0 = 1_000_000;
    // The ladder starts on `a` (the other node is down at first), then `b` comes up.
    nodes[1].health = Health::Down;
    nodes[1].seen_ms_ago = None;
    let placed = run(&jobs, &nodes, &Table::default(), t0);
    assert_eq!(node_of(&placed, "transcode:l"), Some("a"));
    nodes[1].health = Health::Up;
    nodes[1].seen_ms_ago = Some(0);

    // `a` reports a degraded GPU: the ladder runs with a rendition on the CPU. Within the
    // hold of its placement it stays.
    report(&mut nodes, &placed.table, &degraded_usage("transcode:l"));
    nodes[0].transcode.as_mut().unwrap().gpus[0].degraded = true;
    let early = run(&jobs, &nodes, &placed.table, t0 + 5 * MINUTE);
    assert_eq!(node_of(&early, "transcode:l"), Some("a"));
    assert!(early.moves.is_empty());

    // After the hold `b`, where the whole ladder fits on its GPU, takes it.
    let moved = run(&jobs, &nodes, &placed.table, t0 + 11 * MINUTE);
    assert_eq!(node_of(&moved, "transcode:l"), Some("b"));
    assert_eq!(moved.moves[0].cause, MoveCause::GpuDegraded);
    assert_eq!(moved.moves[0].from.as_deref(), Some("a"));

    // The old node's GPU recovers while `b` now degrades: the ladder stays on `b` for the
    // hold (no oscillation), and only after it may it go back.
    let mut after = nodes.clone();
    after[0].transcode.as_mut().unwrap().gpus[0].degraded = false;
    // Make-before-break: `b` reports the job on air and `a` stops it.
    for n in &mut after {
        n.table = moved.table.version();
        n.jobs.clear();
        if let Some(nt) = n.transcode.as_mut() {
            nt.jobs.clear();
        }
    }
    after[1].jobs.insert(
        "transcode:l".to_owned(),
        Reported {
            generation: moved.table.entries["transcode:l"].generation,
            state: JobState::Running,
            handover: false,
            mbps: None,
        },
    );
    after[1].transcode.as_mut().unwrap().gpus[0].degraded = true;
    after[1]
        .transcode
        .as_mut()
        .unwrap()
        .jobs
        .extend(degraded_usage("transcode:l"));
    let t1 = t0 + 11 * MINUTE;
    let settled = run(&jobs, &after, &moved.table, t1 + 5_000);
    assert_eq!(node_of(&settled, "transcode:l"), Some("b"));
    let held = run(&jobs, &after, &settled.table, t1 + 9 * MINUTE);
    assert_eq!(node_of(&held, "transcode:l"), Some("b"));
    assert!(held.moves.is_empty());
    let back = run(&jobs, &after, &settled.table, t1 + 11 * MINUTE);
    assert_eq!(node_of(&back, "transcode:l"), Some("a"));
    assert_eq!(back.moves[0].cause, MoveCause::GpuDegraded);
}

#[test]
fn a_degraded_ladder_stays_when_no_other_node_fits_it_on_gpus() {
    let jobs = [tc("l", &["a", "b"], ladder(2, HwKind::Nvenc, OnFull::Cpu))];
    let mut nodes = [gpu_node("a", 1, 6), cpu_node("b", 64.0)];
    let t0 = 1_000_000;
    let placed = run(&jobs, &nodes, &Table::default(), t0);
    assert_eq!(node_of(&placed, "transcode:l"), Some("a"));
    report(&mut nodes, &placed.table, &degraded_usage("transcode:l"));
    let out = run(&jobs, &nodes, &placed.table, t0 + 30 * MINUTE);
    // `b` could only encode it in software: not better than what runs.
    assert_eq!(node_of(&out, "transcode:l"), Some("a"));
    assert!(out.moves.is_empty());
}

#[test]
fn ladders_are_not_rebalanced_for_balance() {
    let jobs: Vec<Job> = (0..3)
        .map(|i| {
            tc(
                &format!("l{i}"),
                &["a", "b"],
                ladder(1, HwKind::Nvenc, OnFull::Cpu),
            )
        })
        .collect();
    let mut nodes = [gpu_node("a", 1, 16), gpu_node("b", 1, 16)];
    // Everything started on `a`: `b` was down.
    nodes[1].health = Health::Down;
    nodes[1].seen_ms_ago = None;
    let placed = run(&jobs, &nodes, &Table::default(), 0);
    assert!(placed.table.entries.values().all(|e| e.node == "a"));
    nodes[1].health = Health::Up;
    nodes[1].seen_ms_ago = Some(0);
    report(&mut nodes, &placed.table, &BTreeMap::new());
    let out = schedule(Input {
        jobs: &jobs,
        nodes: &nodes,
        previous: &placed.table,
        term: 1,
        now_ms: 20 * MINUTE,
        term_age_ms: 10_000_000,
        settings: &settings(),
        requests: &Requests {
            moves: Vec::new(),
            rebalance: true,
        },
        last_auto_ms: None,
        upgrades: &crate::cluster::scheduler::GpuUpgrades::default(),
    });
    assert!(out.moves.is_empty(), "{:?}", out.moves);
}

fn software_usage(jobs: &[&str]) -> BTreeMap<String, JobUsage> {
    jobs.iter()
        .map(|id| {
            (
                (*id).to_owned(),
                JobUsage {
                    gpu: Vec::new(),
                    cpu_cores: Some(6.0),
                    gpu_degraded: false,
                    software: true,
                },
            )
        })
        .collect()
}

/// One round with rule 5c's memory and settings.
fn round(
    jobs: &[Job],
    nodes: &[NodeFacts],
    previous: &Table,
    now_ms: u64,
    upgrades: &GpuUpgrades,
    settings: &Settings,
) -> Output {
    schedule(Input {
        jobs,
        nodes,
        previous,
        term: previous.term.max(1),
        now_ms,
        term_age_ms: 10_000_000,
        settings,
        requests: &Requests::default(),
        last_auto_ms: None,
        upgrades,
    })
}

/// A cold start: the GPU node is down when the ladders are placed, so the CPU node gets them
/// (the last resort, but the only candidate). Then the GPU node comes up and the CPU node
/// reports the ladders running in software.
fn cold_start(ids: &[&str], gpu_sessions: u32) -> (Vec<Job>, [NodeFacts; 2], Table) {
    let jobs: Vec<Job> = ids
        .iter()
        .map(|id| tc(id, &["gpu", "cpu"], ladder(2, HwKind::Auto, OnFull::Cpu)))
        .collect();
    let mut nodes = [gpu_node("gpu", 1, gpu_sessions), cpu_node("cpu", 64.0)];
    nodes[0].health = Health::Down;
    nodes[0].seen_ms_ago = None;
    let placed = run(&jobs, &nodes, &Table::default(), 0);
    for id in ids {
        assert_eq!(node_of(&placed, &format!("transcode:{id}")), Some("cpu"));
    }
    nodes[0].health = Health::Up;
    nodes[0].seen_ms_ago = Some(0);
    let job_ids: Vec<String> = ids.iter().map(|id| format!("transcode:{id}")).collect();
    let refs: Vec<&str> = job_ids.iter().map(String::as_str).collect();
    report(&mut nodes, &placed.table, &software_usage(&refs));
    (jobs, nodes, placed.table)
}

#[test]
fn a_ladder_in_software_moves_once_to_a_gpu_node_that_has_had_room() {
    let (jobs, nodes, table) = cold_start(&["l"], 16);
    let s = settings();
    let t0 = 20 * MINUTE;
    // The GPU node has room: the clock of the hysteresis starts, nothing moves yet.
    let first = round(&jobs, &nodes, &table, t0, &GpuUpgrades::default(), &s);
    assert!(first.moves.is_empty(), "{:?}", first.moves);
    assert_eq!(first.upgrades.room_since.get("transcode:l"), Some(&t0));
    // Still within `gpu_upgrade_after_ms`: no move, the start is kept.
    let early = round(&jobs, &nodes, &table, t0 + MINUTE, &first.upgrades, &s);
    assert!(early.moves.is_empty());
    assert_eq!(early.upgrades.room_since.get("transcode:l"), Some(&t0));
    // After it: make-before-break to the GPU node, the CPU node keeps it until then.
    let now = t0 + GPU_UPGRADE_AFTER_MS;
    let moved = round(&jobs, &nodes, &table, now, &early.upgrades, &s);
    assert_eq!(
        moved.moves,
        vec![Move {
            job: "transcode:l".to_owned(),
            from: Some("cpu".to_owned()),
            to: "gpu".to_owned(),
            cause: MoveCause::GpuUpgrade,
        }]
    );
    let e = &moved.table.entries["transcode:l"];
    assert_eq!(e.node, "gpu");
    assert_eq!(e.handover_from.as_deref(), Some("cpu"));
    assert_eq!(e.cause, Some(MoveCause::GpuUpgrade));
    assert_eq!(moved.upgrades.last_ms.get("transcode:l"), Some(&now));
    assert!(moved.upgrades.room_since.is_empty());

    // The new node delivers on its GPU: the handover ends, nothing moves again.
    let mut after = nodes;
    report(&mut after, &moved.table, &BTreeMap::new());
    for n in &mut after {
        n.jobs.retain(|_, r| !r.handover);
    }
    let done = round(
        &jobs,
        &after,
        &moved.table,
        now + 5_000,
        &moved.upgrades,
        &s,
    );
    assert_eq!(done.table.entries["transcode:l"].handover_from, None);
    assert!(done.moves.is_empty());
}

#[test]
fn a_ladder_moves_to_a_gpu_at_most_once_per_hold() {
    // The ladder moved to `gpu` but ended up in software there too (the GPU was taken by
    // something the controller does not place); a second GPU node has room. Within the hold
    // of the first move it stays; after it, it may move again.
    let jobs = [tc(
        "l",
        &["gpu", "gpu2", "cpu"],
        ladder(2, HwKind::Auto, OnFull::Cpu),
    )];
    let mut nodes = [
        gpu_node("gpu", 1, 16),
        gpu_node("gpu2", 1, 16),
        cpu_node("cpu", 64.0),
    ];
    let t0 = 30 * MINUTE;
    let mut table = run(&jobs, &nodes, &Table::default(), 0).table;
    let at = node_of_table(&table, "transcode:l");
    let other = if at == "gpu" { "gpu2" } else { "gpu" };
    // It runs in software where it is, and its GPU is full.
    let busy = nodes.iter_mut().find(|n| n.id == at).unwrap();
    busy.transcode.as_mut().unwrap().gpus[0].sessions = 16;
    report(&mut nodes, &table, &software_usage(&["transcode:l"]));
    table.entries.get_mut("transcode:l").unwrap().cause = Some(MoveCause::GpuUpgrade);
    let s = settings();
    let upgrades = GpuUpgrades {
        room_since: BTreeMap::from([("transcode:l".to_owned(), 0)]),
        last_ms: BTreeMap::from([("transcode:l".to_owned(), t0)]),
    };
    let held = round(&jobs, &nodes, &table, t0 + 9 * MINUTE, &upgrades, &s);
    assert!(held.moves.is_empty(), "{:?}", held.moves);
    assert!(held.upgrades.last_ms.contains_key("transcode:l"));
    // After the hold the memory of the move is gone and the hysteresis starts again.
    let later = t0 + GPU_UPGRADE_HOLD_MS;
    let next = round(&jobs, &nodes, &table, later, &held.upgrades, &s);
    assert!(next.moves.is_empty());
    assert!(next.upgrades.last_ms.is_empty());
    let moved = round(
        &jobs,
        &nodes,
        &table,
        later + GPU_UPGRADE_AFTER_MS,
        &next.upgrades,
        &s,
    );
    assert_eq!(moved.moves.len(), 1, "{:?}", moved.moves);
    assert_eq!(moved.moves[0].to, other);
    assert_eq!(moved.moves[0].cause, MoveCause::GpuUpgrade);
}

fn node_of_table(table: &Table, job: &str) -> String {
    table.entries[job].node.clone()
}

#[test]
fn the_room_must_last_for_the_whole_wait() {
    let (jobs, mut nodes, table) = cold_start(&["l"], 16);
    let s = settings();
    let t0 = 20 * MINUTE;
    let first = round(&jobs, &nodes, &table, t0, &GpuUpgrades::default(), &s);
    assert!(first.upgrades.room_since.contains_key("transcode:l"));
    // The GPU fills up for a round: the wait starts over.
    nodes[0].transcode.as_mut().unwrap().gpus[0].sessions = 16;
    let full = round(&jobs, &nodes, &table, t0 + MINUTE, &first.upgrades, &s);
    assert!(full.upgrades.room_since.is_empty());
    nodes[0].transcode.as_mut().unwrap().gpus[0].sessions = 0;
    let back = round(&jobs, &nodes, &table, t0 + 2 * MINUTE, &full.upgrades, &s);
    assert_eq!(
        back.upgrades.room_since.get("transcode:l"),
        Some(&(t0 + 2 * MINUTE))
    );
    // `gpu_upgrade_after_ms` after the first sighting is not enough: it counts from the
    // second.
    let early = round(
        &jobs,
        &nodes,
        &table,
        t0 + GPU_UPGRADE_AFTER_MS + MINUTE,
        &back.upgrades,
        &s,
    );
    assert!(early.moves.is_empty());
    let moved = round(
        &jobs,
        &nodes,
        &table,
        t0 + 2 * MINUTE + GPU_UPGRADE_AFTER_MS,
        &early.upgrades,
        &s,
    );
    assert_eq!(moved.moves.len(), 1);
}

#[test]
fn only_a_node_that_fits_the_whole_ladder_on_gpus_is_an_upgrade() {
    // The GPU node has room for the decode and one rendition of two: a partial fit is not
    // worth a move.
    let (jobs, nodes, table) = cold_start(&["l"], 2);
    let s = settings();
    let first = round(&jobs, &nodes, &table, 0, &GpuUpgrades::default(), &s);
    assert!(first.upgrades.room_since.is_empty());
    let out = round(&jobs, &nodes, &table, 30 * MINUTE, &first.upgrades, &s);
    assert!(out.moves.is_empty(), "{:?}", out.moves);
}

#[test]
fn a_ladder_put_there_by_hand_opted_out_or_with_the_rule_off_stays() {
    let s = settings();
    let wait = |jobs: &[Job], nodes: &[NodeFacts], table: &Table, s: &Settings| {
        let first = round(jobs, nodes, table, 0, &GpuUpgrades::default(), s);
        round(jobs, nodes, table, 30 * MINUTE, &first.upgrades, s)
    };
    // Moved to the CPU node by hand: the operator's choice stays.
    let (jobs, nodes, mut table) = cold_start(&["l"], 16);
    table.entries.get_mut("transcode:l").unwrap().cause = Some(MoveCause::Manual);
    assert!(wait(&jobs, &nodes, &table, &s).moves.is_empty());
    // `placement.gpu_upgrade: false`.
    let (mut jobs, nodes, table) = cold_start(&["l"], 16);
    jobs[0].transcode.as_mut().unwrap().gpu_upgrade = false;
    assert!(wait(&jobs, &nodes, &table, &s).moves.is_empty());
    // `cluster.scheduler.gpu_upgrade: false`.
    let (jobs, nodes, table) = cold_start(&["l"], 16);
    let off = settings().with_gpu_upgrade(false, 120);
    let out = wait(&jobs, &nodes, &table, &off);
    assert!(out.moves.is_empty());
    assert!(out.upgrades.room_since.is_empty());
    // An exclusive ladder (a rendition with a push output) would be break-before-make: it
    // stays.
    let (mut jobs, nodes, table) = cold_start(&["l"], 16);
    jobs[0].exclusive = vec!["push output mc (udp)".to_owned()];
    assert!(wait(&jobs, &nodes, &table, &s).moves.is_empty());
    // A node that does not report the ladder in software (an older version, or a worker that
    // has not started) gives no reason to move it.
    let (jobs, mut nodes, table) = cold_start(&["l"], 16);
    report(&mut nodes, &table, &BTreeMap::new());
    assert!(wait(&jobs, &nodes, &table, &s).moves.is_empty());
    // And the rule is on by default: the same cold start moves.
    let (jobs, nodes, table) = cold_start(&["l"], 16);
    assert_eq!(wait(&jobs, &nodes, &table, &s).moves.len(), 1);
}

#[test]
fn one_ladder_reaches_a_gpu_node_per_round() {
    let (jobs, nodes, table) = cold_start(&["a", "b"], 16);
    let s = settings();
    let first = round(&jobs, &nodes, &table, 0, &GpuUpgrades::default(), &s);
    assert_eq!(first.upgrades.room_since.len(), 2);
    let now = GPU_UPGRADE_AFTER_MS;
    let one = round(&jobs, &nodes, &table, now, &first.upgrades, &s);
    assert_eq!(one.moves.len(), 1, "{:?}", one.moves);
    assert_eq!(one.moves[0].job, "transcode:a");
    // The other keeps its wait and goes in a later round (its wait is over already).
    assert!(one.upgrades.room_since.contains_key("transcode:b"));
    let two = round(&jobs, &nodes, &one.table, now + 1000, &one.upgrades, &s);
    assert_eq!(two.moves.len(), 1, "{:?}", two.moves);
    assert_eq!(two.moves[0].job, "transcode:b");
    assert_eq!(two.table.entries["transcode:b"].node, "gpu");
}

#[test]
fn spare_gpu_capacity_is_not_invented_for_a_node_that_did_not_report() {
    // A node that has not reported its capabilities (no probe yet) is not checked, but a node
    // that is known to have a GPU for the ladder is preferred.
    let mut unknown = NodeFacts::up("u");
    unknown.capacity = [Some(64.0), None, None, None];
    let jobs = [tc("l", &["u", "g"], ladder(2, HwKind::Nvenc, OnFull::Cpu))];
    let out = run(
        &jobs,
        &[unknown.clone(), gpu_node("g", 1, 6)],
        &Table::default(),
        0,
    );
    assert_eq!(node_of(&out, "transcode:l"), Some("g"));
    let out = run(&jobs, &[unknown], &Table::default(), 0);
    assert_eq!(node_of(&out, "transcode:l"), Some("u"));
}

#[test]
fn the_gpu_table_of_the_round_follows_the_jobs_it_charged() {
    // Property of the accounting: after a round the sessions the plans of the jobs of a node
    // take never exceed what the node's GPUs allow (with `fail`, nothing may spill).
    let nodes = [gpu_node("a", 2, 7), gpu_node("b", 1, 5)];
    let jobs: Vec<Job> = (0..9)
        .map(|i| {
            tc(
                &format!("l{i}"),
                &["a", "b"],
                ladder(1 + i % 3, HwKind::Nvenc, OnFull::Fail),
            )
        })
        .collect();
    let out = run(&jobs, &nodes, &Table::default(), 0);
    let mut sessions: BTreeMap<String, u32> = BTreeMap::new();
    for (id, e) in &out.table.entries {
        let j = jobs.iter().find(|j| j.id == *id).unwrap();
        let renditions = u32::try_from(j.transcode.as_ref().unwrap().renditions.len()).unwrap();
        *sessions.entry(e.node.clone()).or_default() += renditions + 1;
    }
    assert!(sessions["a"] <= 14, "{sessions:?}");
    assert!(sessions["b"] <= 5, "{sessions:?}");
    assert_eq!(
        out.table.entries.len() + out.table.pending.len(),
        jobs.len()
    );
}

/// The ingest job of an inline stream's source and its transcode job, which prefers the node
/// of that ingest job (AD-75).
fn inline_pair(ingest_on: &[&str], tc_on: &[&str], t: TranscodeDemand) -> [Job; 2] {
    let ingest = crate::cluster::scheduler::tests::job("ingest:tv~source", ingest_on);
    let mut transcode = tc("tv~transcode", tc_on, t);
    transcode.subject = "tv".to_owned();
    transcode.near = Some("ingest:tv~source".to_owned());
    [ingest, transcode]
}

#[test]
fn an_inline_transcoder_prefers_the_node_that_ingests_its_source() {
    // Two equal GPU nodes; the source is ingested on `b` only (its group has one member).
    let nodes = [gpu_node("a", 1, 6), gpu_node("b", 1, 6)];
    let ladder2 = || ladder(2, HwKind::Nvenc, OnFull::Fail);
    let jobs = inline_pair(&["b"], &["a", "b"], ladder2());
    let out = run(&jobs, &nodes, &Table::default(), 0);
    assert_eq!(node_of(&out, "ingest:tv~source"), Some("b"));
    assert_eq!(
        node_of(&out, "transcode:tv~transcode"),
        Some("b"),
        "no link hop between ingest and transcoding"
    );
    // Without the preference the tie goes to the node with less load (here `a`, which runs
    // nothing yet): the preference is what puts it on `b`.
    let mut plain = jobs.clone();
    plain[1].near = None;
    let out = run(&plain, &nodes, &Table::default(), 0);
    assert_eq!(node_of(&out, "transcode:tv~transcode"), Some("a"));
    // The ingest job placed in an earlier round counts too.
    let mut only_tc = run(&jobs, &nodes, &Table::default(), 0).table;
    only_tc.entries.remove("transcode:tv~transcode");
    let out = run(&jobs, &nodes, &only_tc, 0);
    assert_eq!(node_of(&out, "transcode:tv~transcode"), Some("b"));
}

#[test]
fn the_ingest_preference_never_costs_a_gpu_tier_or_clearly_more_load() {
    let ladder2 = || ladder(2, HwKind::Nvenc, OnFull::Cpu);
    // The ingest node has no GPU: the ladder goes to the GPU node all the same.
    let nodes = [gpu_node("gpu", 1, 6), cpu_node("ing", 64.0)];
    let jobs = inline_pair(&["ing"], &["gpu", "ing"], ladder2());
    let out = run(&jobs, &nodes, &Table::default(), 0);
    assert_eq!(node_of(&out, "ingest:tv~source"), Some("ing"));
    assert_eq!(node_of(&out, "transcode:tv~transcode"), Some("gpu"));
    // The ingest node has clearly less room for the ladder (half of its GPU sessions left
    // against three quarters on the other): not equally good, so the emptier node wins.
    let nodes = [gpu_node("a", 1, 12), gpu_node("b", 1, 6)];
    let jobs = inline_pair(&["b"], &["a", "b"], ladder2());
    let out = run(&jobs, &nodes, &Table::default(), 0);
    assert_eq!(node_of(&out, "transcode:tv~transcode"), Some("a"));
}

/// A cluster of `a` and the weak node `b` with the ladder `web-ladder` (profile `hd`: 1080p and
/// 720p on NVENC, `on_full: fail`) placed in the group of `b` alone. `policy` is the
/// `transcoding` of `b` (`null`: none).
fn node_policy_config(policy: &str) -> gammity_config::model::Config {
    let text = format!(
        r#"{{ "version": 1,
          "transcode_profiles": [ {{ "id": "hd", "hw": "nvenc", "on_full": "fail",
            "renditions": [
              {{ "id": "hd", "video": {{ "codec": "h264", "width": 1920, "height": 1080, "bitrate_kbps": 6000 }} }},
              {{ "id": "sd", "video": {{ "codec": "h264", "width": 1280, "height": 720, "bitrate_kbps": 3000 }} }} ] }} ],
          "streams": [ {{ "id": "web", "inputs": [ {{ "id": "i", "type": "udp", "address": "239.255.0.1" }} ] }} ],
          "transcoders": [ {{ "id": "web-ladder", "source": "web", "profile": "hd",
                              "placement": {{ "group": "weak" }} }} ],
          "cluster": {{ "id": "a", "secret": "0123456789abcdef0123456789abcdef", "allow_plaintext": true,
            "nodes": [ {{ "id": "a", "url": "http://127.0.0.1:1", "roles": ["transcode"] }},
                       {{ "id": "b", "url": "http://127.0.0.1:2", "roles": ["transcode"],
                          "transcoding": {policy} }} ],
            "groups": [ {{ "id": "weak", "nodes": ["b"], "roles": ["transcode"] }} ] }} }}"#
    );
    serde_json::from_str(&text).unwrap()
}

#[test]
fn a_ladder_too_heavy_for_the_weak_node_fits_with_its_override() {
    // One GPU with room for sessions but 450 MiB of video memory: the decode (155 MiB), 1080p
    // (199 MiB) and 720p (159 MiB) of the profile need 513 MiB.
    let mut weak = gpu_node("b", 1, 8);
    weak.transcode.as_mut().unwrap().gpus[0].memory_max_mb = Some(450);
    let nodes = [weak];

    let plain = crate::cluster::jobs::extract(&node_policy_config("null"));
    let job = plain
        .iter()
        .find(|j| j.id == "transcode:web-ladder")
        .unwrap();
    assert!(
        job.transcode_by_node.is_empty(),
        "no policy, no per-node demand"
    );
    let out = run(&plain, &nodes, &Table::default(), 0);
    let pending = &out.table.pending["transcode:web-ladder"];
    assert_eq!(pending.code, PendingCode::NoCapacity);
    assert!(pending.message.contains("on_full"), "{}", pending.message);

    // The weak node runs the same renditions at 540p and 360p: 155 + 145 + 135 MiB fit.
    let lighter = crate::cluster::jobs::extract(&node_policy_config(
        r#"{ "profiles": [ { "id": "hd", "rendition_overrides": [
              { "id": "hd", "video": { "width": 960, "height": 540, "bitrate_kbps": 2500 } },
              { "id": "sd", "video": { "width": 640, "height": 360, "bitrate_kbps": 1200 } } ] } ] }"#,
    ));
    let job = lighter
        .iter()
        .find(|j| j.id == "transcode:web-ladder")
        .unwrap();
    // The profile's demand stays for every other node; the weak node has its own, with the
    // same rendition ids.
    assert_eq!(job.transcode.as_ref().unwrap().renditions[0].memory_mb, 199);
    let on_b = job.transcode_on("b").unwrap();
    let ids: Vec<&str> = on_b.renditions.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["hd", "sd"]);
    assert_eq!(
        on_b.renditions
            .iter()
            .map(|r| r.memory_mb)
            .collect::<Vec<_>>(),
        [145, 135]
    );
    assert_eq!(job.transcode_on("a"), job.transcode.as_ref());
    let out = run(&lighter, &nodes, &Table::default(), 0);
    assert!(out.table.pending.is_empty(), "{:?}", out.table.pending);
    assert_eq!(node_of(&out, "transcode:web-ladder"), Some("b"));

    // A node override of `hw` works the same way: in software on a node without a GPU.
    let cpu_only = [cpu_node("b", 16.0)];
    let out = run(&plain, &cpu_only, &Table::default(), 0);
    assert!(out.table.pending.contains_key("transcode:web-ladder"));
    let software = crate::cluster::jobs::extract(&node_policy_config(
        r#"{ "profiles": [ { "id": "hd", "hw": "none" } ] }"#,
    ));
    let out = run(&software, &cpu_only, &Table::default(), 0);
    assert_eq!(node_of(&out, "transcode:web-ladder"), Some("b"));
}
