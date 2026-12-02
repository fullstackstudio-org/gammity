//! The scheduler and transcode ladders (task 15.8) with fake node reports: GPU sessions are
//! respected across nodes, capabilities are constraints, the CPU is a last resort, what a
//! running ladder holds replaces the estimate, a degraded GPU moves a ladder once, and a ladder
//! that moved does not move back within the hold.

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
    });
    assert!(out.moves.is_empty(), "{:?}", out.moves);
}

#[test]
fn a_ladder_kept_in_software_stays_when_a_gpu_node_joins_later() {
    // The GPU node is not up yet when the ladder is placed (a cold start where it joins a
    // second late): the CPU node gets it, the last resort but the only candidate.
    let jobs = [tc(
        "l",
        &["gpu", "cpu"],
        ladder(2, HwKind::Auto, OnFull::Cpu),
    )];
    let mut nodes = [gpu_node("gpu", 1, 16), cpu_node("cpu", 64.0)];
    nodes[0].health = Health::Down;
    nodes[0].seen_ms_ago = None;
    let placed = run(&jobs, &nodes, &Table::default(), 0);
    assert_eq!(node_of(&placed, "transcode:l"), Some("cpu"));
    // The GPU node comes up with room for the whole ladder. A kept ladder is not moved for a
    // better fit (by design, docs/cluster.md "Transcode ladders"): only a degraded GPU, a
    // failover, a drain or a manual move takes it off the CPU node.
    nodes[0].health = Health::Up;
    nodes[0].seen_ms_ago = Some(0);
    report(&mut nodes, &placed.table, &BTreeMap::new());
    let out = run(&jobs, &nodes, &placed.table, 20 * MINUTE);
    assert_eq!(node_of(&out, "transcode:l"), Some("cpu"));
    assert!(out.moves.is_empty(), "{:?}", out.moves);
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
