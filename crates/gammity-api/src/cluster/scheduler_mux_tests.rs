//! Multiplex jobs (`mux:<id>`) in the scheduler, with fake node reports: the job a placed (or
//! pinned) multiplex becomes, placement in its group, the adapter constraint of a modulator
//! card, failover after the fence, and a move that never lets two nodes send: the real
//! placement of each node (its gates, from the real stage derivation) is driven through the
//! hand-over and asked at every step.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use gammity_config::Config;

use super::*;
use crate::cluster::assignments::{Placement, RunningJob};
use crate::cluster::capacity::reported;
use crate::cluster::jobs::{self, JobKind};
use crate::cluster::stage::{self, StageInput};

const SECRET: &str = "0123456789abcdef0123456789abcdef";

/// A cluster of `a` (controller), `b` and `c`, all in the group `mux`, with one stream and one
/// multiplex `m` whose extra keys are `mux_extra` and whose outputs are `outputs`.
fn config_with(roles_a: &str, mux_extra: &str, outputs: &str) -> Config {
    let text = format!(
        r#"{{ "version": 1,
          "streams": [ {{ "id": "tv", "inputs": [ {{ "id": "i", "type": "udp", "address": "239.255.0.1" }} ] }} ],
          "multiplexes": [ {{ "id": "m", "tsid": 1, "onid": 1, "bitrate_kbps": 12000,
              "network_id": 1, "network_name": "n",
              "services": [ {{ "stream": "tv", "service_id": 1 }} ],
              "outputs": {outputs} {mux_extra} }} ],
          "cluster": {{ "id": "a", "secret": "{SECRET}", "allow_plaintext": true,
            "nodes": [ {{ "id": "a", "url": "http://127.0.0.1:1", "roles": {roles_a} }},
                       {{ "id": "b", "url": "http://127.0.0.1:2", "roles": ["ingest"] }},
                       {{ "id": "c", "url": "http://127.0.0.1:3", "roles": ["ingest"] }} ],
            "groups": [ {{ "id": "mux", "nodes": ["a", "b", "c"], "roles": ["ingest"] }} ] }} }}"#
    );
    serde_json::from_str(&text).unwrap()
}

const UDP: &str = r#"[ { "type": "udp", "id": "mc", "address": "239.9.9.9", "port": 1234 } ]"#;

fn config(mux_extra: &str) -> Config {
    config_with(r#"["controller", "ingest"]"#, mux_extra, UDP)
}

fn run(jobs: &[Job], nodes: &[NodeFacts], previous: &Table, now_ms: u64) -> Output {
    run_req(jobs, nodes, previous, now_ms, &Requests::default())
}

fn run_req(
    jobs: &[Job],
    nodes: &[NodeFacts],
    previous: &Table,
    now_ms: u64,
    requests: &Requests,
) -> Output {
    schedule(Input {
        jobs,
        nodes,
        previous,
        term: previous.term.max(1),
        now_ms,
        term_age_ms: 1_000_000,
        settings: &Settings::for_lease(3000, RebalanceMode::Manual),
        requests,
        last_auto_ms: None,
    })
}

fn node_of<'a>(out: &'a Output, job: &str) -> Option<&'a str> {
    out.table.entries.get(job).map(|e| e.node.as_str())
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
                    capacity::Reported {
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

fn with_tuners(id: &str, tuners: &[&str]) -> NodeFacts {
    let mut n = NodeFacts::up(id);
    n.tuners = tuners.iter().map(|t| (*t).to_owned()).collect();
    n
}

#[test]
fn a_placed_multiplex_is_an_exclusive_job_placed_in_its_group() {
    let c = config(r#", "placement": { "group": "mux", "priority": 4 }"#);
    let jobs = jobs::extract(&c);
    assert_eq!(jobs.len(), 1);
    let m = &jobs[0];
    assert_eq!((m.id.as_str(), m.kind), ("mux:m", JobKind::Mux));
    assert_eq!(m.candidates, ["a", "b", "c"]);
    assert_eq!(m.priority, 4);
    assert_eq!(m.exclusive, ["push output mc (udp)"]);
    assert!(!m.stops_slowly(), "a gated push output, no Simulcrypt");
    assert!((m.demand.mbps_out - 12.0).abs() < 1e-9);
    let nodes = [NodeFacts::up("a"), NodeFacts::up("b"), NodeFacts::up("c")];
    let out = run(&jobs, &nodes, &Table::default(), 0);
    assert!(
        ["a", "b", "c"].contains(&node_of(&out, "mux:m").unwrap()),
        "{out:?}"
    );
    assert!(out.table.entries["mux:m"].exclusive);
    // Deterministic.
    assert_eq!(run(&jobs, &nodes, &Table::default(), 0).table, out.table);
}

#[test]
fn a_multiplex_named_to_one_node_is_a_pinned_job() {
    let c = config(r#", "cluster": { "nodes": ["b"] }"#);
    let jobs = jobs::extract(&c);
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].candidates, ["b"]);
    assert_eq!(jobs[0].group, "b");
    let mut nodes = vec![NodeFacts::up("a"), NodeFacts::up("b"), NodeFacts::up("c")];
    let out = run(&jobs, &nodes, &Table::default(), 0);
    assert_eq!(node_of(&out, "mux:m"), Some("b"));
    // b dies: a pinned job has nowhere else to go.
    report(&mut nodes, &out.table);
    nodes[1].health = Health::Down;
    nodes[1].seen_ms_ago = Some(1_000_000);
    let out = run(&jobs, &nodes, &out.table, 1_000_000);
    assert_eq!(node_of(&out, "mux:m"), None);
    assert_eq!(out.table.pending["mux:m"].code, PendingCode::NoCandidates);
    // Without a push output, or without a controller, nothing is pinned: it simply runs
    // on its node, as before placement existed.
    let http = r#"[ { "type": "http_ts", "id": "play" } ]"#;
    let no_push = config_with(
        r#"["controller", "ingest"]"#,
        r#", "cluster": { "nodes": ["b"] }"#,
        http,
    );
    assert!(jobs::extract(&no_push).is_empty());
    let no_controller = config_with(r#"["ingest"]"#, r#", "cluster": { "nodes": ["b"] }"#, UDP);
    assert!(jobs::extract(&no_controller).is_empty());
}

#[test]
fn the_modulator_card_constraint_holds_through_failover() {
    let c = config(r#", "placement": { "group": "mux", "adapters": ["mod1"] }"#);
    let jobs = jobs::extract(&c);
    assert_eq!(jobs[0].adapters, ["mod1"]);
    let mut nodes = vec![
        NodeFacts::up("a"),
        with_tuners("b", &["mod1"]),
        with_tuners("c", &["mod1", "sat1"]),
    ];
    let first = run(&jobs, &nodes, &Table::default(), 0);
    let holder = node_of(&first, "mux:m").unwrap().to_owned();
    assert_ne!(holder, "a", "a has no modulator card");
    let other = if holder == "b" { "c" } else { "b" };
    // The holder dies: after the fence the multiplex moves to the other node with a card,
    // never to a.
    report(&mut nodes, &first.table);
    let i = if holder == "b" { 1 } else { 2 };
    nodes[i].health = Health::Down;
    nodes[i].seen_ms_ago = Some(1_000_000);
    let second = run(&jobs, &nodes, &first.table, 1_000_000);
    assert_eq!(node_of(&second, "mux:m"), Some(other));
    // The other one dies too: it waits, saying why.
    report(&mut nodes, &second.table);
    let j = if other == "b" { 1 } else { 2 };
    nodes[j].health = Health::Down;
    nodes[j].seen_ms_ago = Some(1_000_000);
    let third = run(&jobs, &nodes, &second.table, 2_000_000);
    assert_eq!(node_of(&third, "mux:m"), None);
    let p = &third.table.pending["mux:m"];
    assert_eq!(p.code, PendingCode::NoCandidates);
    assert!(p.message.contains("a: no adapter mod1"), "{}", p.message);
}

#[test]
fn a_failed_node_loses_its_multiplex_only_after_the_fence() {
    let c = config(r#", "placement": { "group": "mux" }"#);
    let jobs = jobs::extract(&c);
    let mut nodes = vec![NodeFacts::up("a"), NodeFacts::up("b"), NodeFacts::up("c")];
    let first = run(&jobs, &nodes, &Table::default(), 0);
    let holder = node_of(&first, "mux:m").unwrap().to_owned();
    let i = ["a", "b", "c"].iter().position(|n| *n == holder).unwrap();
    report(&mut nodes, &first.table);
    let s = Settings::for_lease(3000, RebalanceMode::Manual);
    nodes[i].health = Health::Down;
    nodes[i].seen_ms_ago = Some(s.fence_ms - 1);
    let early = run(&jobs, &nodes, &first.table, 10_000);
    assert_eq!(
        node_of(&early, "mux:m"),
        Some(holder.as_str()),
        "within the fence the silent node may still send"
    );
    nodes[i].seen_ms_ago = Some(s.fence_ms);
    let later = run(&jobs, &nodes, &early.table, 20_000);
    let to = node_of(&later, "mux:m").unwrap();
    assert_ne!(to, holder);
    let m = later.moves.iter().find(|m| m.job == "mux:m").unwrap();
    assert_eq!(
        (m.from.as_deref(), m.cause),
        (Some(holder.as_str()), MoveCause::Failover)
    );
}

/// The clock of the placements of this test: fixed, far before every fence's end.
fn fixed_now() -> u64 {
    1_000
}

/// One node: its real placement, with the gate of `mux:m/mc` as the wiring creates it.
struct Node {
    id: &'static str,
    placement: Placement,
}

impl Node {
    fn new(id: &'static str) -> Self {
        let placement = Placement::with_clock(fixed_now);
        let _ = placement.gates().cell("mux:m/mc");
        Self { id, placement }
    }

    /// Applies `table` with a valid fence, derives this node's stage from it (the real
    /// derivation, which sets the gate rules) and tells the placement what the data plane
    /// runs; returns the stage.
    fn apply(&self, c: &Config, table: &Table) -> stage::StageOutput {
        self.placement.set_for_test(table.clone(), Some(1_000_000));
        let out = stage::derive(StageInput {
            file: c,
            own: self.id,
            table,
            fenced_in: true,
        });
        self.placement
            .set_gate_rules(self.id, out.gate_rules.clone());
        let running: BTreeMap<String, RunningJob> = out
            .stage
            .muxes
            .iter()
            .flat_map(|m| m.jobs.iter())
            .map(|j| {
                (
                    j.clone(),
                    RunningJob {
                        gated_only: true,
                        streams: vec!["mux:m".to_owned()],
                        ..RunningJob::default()
                    },
                )
            })
            .collect();
        self.placement
            .set_running(running, BTreeMap::new(), fixed_now());
        out
    }

    fn sends(&self) -> bool {
        self.placement.gates().gate("mux:m/mc").is_open()
    }

    /// What the node reports, as the controller sees it.
    fn facts(&self) -> NodeFacts {
        let r = self
            .placement
            .report_with(self.id, fixed_now(), |_| Some(12_000_000));
        let mut n = NodeFacts::up(self.id);
        n.table = r.table.unwrap_or_default();
        n.jobs = reported(&r.jobs);
        n
    }
}

#[test]
fn a_moved_multiplex_never_sends_from_two_nodes() {
    let c = config(r#", "placement": { "group": "mux" }"#);
    let jobs = jobs::extract(&c);
    let nodes = [Node::new("a"), Node::new("b"), Node::new("c")];
    let facts = |nodes: &[Node]| nodes.iter().map(Node::facts).collect::<Vec<_>>();
    let one_sender = |nodes: &[Node], step: &str| {
        let senders: Vec<&str> = nodes.iter().filter(|n| n.sends()).map(|n| n.id).collect();
        assert!(senders.len() <= 1, "{step}: {senders:?} send at once");
        senders.first().copied()
    };
    let mut table = run(&jobs, &facts(&nodes), &Table::default(), 0).table;
    for n in &nodes {
        n.apply(&c, &table);
    }
    let from = table.entries["mux:m"].node.clone();
    assert_eq!(one_sender(&nodes, "placed"), Some(from.as_str()));
    let to = if from == "a" { "b" } else { "a" };
    // Move it by hand: an exclusive job is break-before-make.
    let req = Requests {
        moves: vec![MoveRequest {
            job: "mux:m".to_owned(),
            to: Some(to.to_owned()),
        }],
        rebalance: false,
    };
    let out = run_req(&jobs, &facts(&nodes), &table, 1000, &req);
    assert!(out.refused.is_empty(), "{:?}", out.refused);
    let p = &out.table.pending["mux:m"];
    assert_eq!(
        (p.code, p.node.as_deref(), p.target.as_deref()),
        (PendingCode::Stopping, Some(from.as_str()), Some(to))
    );
    table = out.table;
    // The target applies the table first: it starts the multiplex with its gate closed (no
    // restart once the job arrives), while the old node still sends.
    let target = nodes.iter().find(|n| n.id == to).unwrap();
    let staged = target.apply(&c, &table);
    assert_eq!(staged.stage.muxes.len(), 1, "started, gated, on the target");
    assert!(staged.stage.muxes[0].jobs.is_empty());
    one_sender(&nodes, "target ready");
    // Until the old node applied the table, the job waits.
    let out = run(&jobs, &facts(&nodes), &table, 2000);
    assert!(!out.table.entries.contains_key("mux:m"));
    table = out.table;
    // The old node applies it: its gate closes at once, and it reports the job fenced.
    let old = nodes.iter().find(|n| n.id == from).unwrap();
    old.apply(&c, &table);
    assert_eq!(one_sender(&nodes, "old stopped"), None);
    assert_eq!(
        old.facts().jobs.get("mux:m").map(|r| r.state),
        None,
        "not running any more"
    );
    let out = run(&jobs, &facts(&nodes), &table, 3000);
    assert_eq!(node_of(&out, "mux:m"), Some(to));
    table = out.table;
    for n in &nodes {
        n.apply(&c, &table);
        one_sender(&nodes, "new table");
    }
    assert_eq!(one_sender(&nodes, "moved"), Some(to));
}
