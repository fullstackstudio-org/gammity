//! Deterministic simulation of the shared config store ([`super::shared_store`]) through
//! controller failovers: thousands of seeded schedules with message loss, delay, duplication
//! and reordering, candidates that crash and restart (only their files survive), controllers
//! that lose their term in the middle of a write (and finish it anyway, as the driver does),
//! and messages of old controllers that arrive long after a newer one took over.
//!
//! The candidates run the real [`Voter`]; the controllers follow the driver of
//! [`super::shared_config`]: adopt (a majority of answers, the highest committed revision,
//! fetched from a candidate that holds it, written again in the new term), then writes, each
//! a put to every candidate and, once a majority acknowledged it, a commit to those that did.
//! A write is acknowledged when a majority committed it, *failed* when the put did not reach a
//! majority, and *unknown* when the commit did not. Controllers take turns with strictly
//! increasing terms (the election of task 15.2 guarantees that; its own simulation checks it).
//!
//! Checked over every schedule, after the chaos and a final controller's adoption:
//! - every acknowledged write is in the final state (an acknowledged change is never lost by a
//!   controller change);
//! - no failed write is in it (a change reported failed never takes effect later);
//! - the final revision is not older than any acknowledged one.
//!
//! A controller that adopts from fewer than a majority must break the first check in some
//! schedules, to show that the check can fail.
//!
//! With node policies (task 9, AD-N8 to AD-N10) the states also carry real shared documents:
//! every node takes less in its own way (a selection of the streams, inputs kept for itself,
//! both, or everything), and a controller writes as the driver does: it applies the
//! acknowledged documents to its own config, adds a stream it takes (and a node that keeps
//! its inputs changes the inputs of a stream it takes), and rebuilds the documents
//! ([`gammity_config::shared::rebuild`]). Checked as well: every stream of an acknowledged
//! write is in the final documents whoever was controller after it (a controller that takes
//! less never shrinks a document), no stream of a failed write is, and no field a controller
//! keeps for itself ever reaches them. A controller that writes only what it takes itself
//! must break that check.

#![allow(
    clippy::unwrap_used,
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::needless_pass_by_value
)]

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

use gammity_config::model::Config;
use gammity_config::shared::{self, Docs, Manifest};
use serde_json::{Value, json};

use super::shared_store::{SharedRev, Voter, is_majority};

/// A small deterministic generator (splitmix64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }

    fn chance(&mut self, p: f64) -> bool {
        ((self.next() >> 11) as f64 / (1u64 << 53) as f64) < p
    }
}

/// The content of a state: the ids of the writes it holds and, with node policies, the
/// shared documents.
#[derive(Debug, Clone, Default)]
struct Content {
    writes: Vec<u64>,
    docs: Option<Docs>,
}

impl Content {
    fn contains(&self, id: &u64) -> bool {
        self.writes.contains(id)
    }
}

/// What node `i` of the policy simulation takes of the shared streams.
fn node_policy(i: usize) -> Value {
    match i % 5 {
        0 => json!({ "streams": { "tags": ["a"] } }),
        1 => json!({ "own": ["inputs"] }),
        2 => json!({}),
        3 => json!({ "streams": { "tags": ["b"] }, "own": ["inputs"] }),
        _ => json!({ "streams": { "tags": ["a", "b"] } }),
    }
}

/// The tag of the streams node `i` adds (one it takes).
fn node_tag(i: usize) -> &'static str {
    match i % 5 {
        0 | 4 => "a",
        1 | 3 => "b",
        _ => "c",
    }
}

/// The config of node `i` of `n` without streams: every node shares the streams and
/// carries the policy of every node.
fn policy_config(n: usize, i: usize) -> Config {
    let nodes: Vec<Value> = (0..n)
        .map(|k| {
            json!({ "id": format!("n{k}"), "url": format!("http://127.0.0.1:{}", 1 + k),
                    "roles": ["controller"], "sync": node_policy(k) })
        })
        .collect();
    gammity_config::load::parse_value(&json!({
        "version": 1,
        "cluster": { "id": format!("n{i}"), "secret": "test-cluster-secret-0123456789abcdef",
                     "allow_plaintext": true, "sync": { "share": ["streams"] }, "nodes": nodes }
    }))
    .unwrap()
}

/// The documents after write `id` of controller `node` on top of `base`, as the driver
/// makes them; `naive`: the controller writes only what it takes (no merge with `base`).
fn policy_write(n: usize, node: usize, base: &Docs, id: u64, naive: bool) -> Docs {
    let local = policy_config(n, node);
    let cluster = local.cluster.clone().unwrap();
    let mut config = shared::overlay(&local, &Manifest::of(&cluster), base).unwrap();
    let mut json = serde_json::to_value(&config).unwrap();
    let mut streams = json["streams"].as_array().cloned().unwrap_or_default();
    if node_policy(node).get("own").is_some()
        && let Some(first) = streams.first_mut()
    {
        // Its own inputs: a local change that must never reach the documents.
        first["inputs"] = json!([{ "type": "file", "id": "f", "path": format!("/own-n{node}") }]);
    }
    streams.push(json!({ "id": format!("w{id}"), "tags": [node_tag(node)],
        "inputs": [{ "type": "file", "id": "f", "path": format!("/n{node}/w{id}") }] }));
    json["streams"] = Value::Array(streams);
    config = gammity_config::load::parse_value(&json).unwrap();
    let pieces = shared::node_pieces(&cluster, &cluster.id).unwrap();
    if naive {
        return shared::extract(&config, &pieces);
    }
    shared::rebuild(base, &config, &pieces, &shared::all_pieces(&cluster))
}

/// The stream ids and input paths of `docs`.
fn doc_streams(docs: &Docs) -> Vec<(String, String)> {
    docs.values()
        .flat_map(|d| d.values())
        .flat_map(|v| v.as_array().cloned().unwrap_or_default())
        .map(|e| {
            (
                e["id"].as_str().unwrap_or("").to_owned(),
                e["inputs"][0]["path"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect()
}

#[derive(Debug, Clone)]
enum Msg {
    Put {
        rev: SharedRev,
        content: Content,
    },
    PutAck {
        rev: SharedRev,
        ok: bool,
    },
    Commit {
        rev: SharedRev,
    },
    CommitAck {
        rev: SharedRev,
        ok: bool,
    },
    Adopt {
        term: u64,
    },
    AdoptAck {
        term: u64,
        committed: Option<Option<SharedRev>>,
    },
    Fetch {
        term: u64,
        rev: SharedRev,
    },
    FetchAck {
        term: u64,
        rev: SharedRev,
        content: Option<Content>,
    },
}

#[derive(Debug, Clone)]
enum Event {
    Deliver {
        from: usize,
        to: usize,
        msg: Msg,
    },
    /// The timeout of a controller's current step (the term and the step number).
    Deadline {
        term: u64,
        step: u64,
    },
    Chaos,
}

struct Node {
    voter: Voter,
    /// The files of the states.
    states: BTreeMap<SharedRev, Content>,
    alive: bool,
}

#[derive(Debug, Clone)]
struct Write {
    rev: SharedRev,
    content: Content,
    /// The client write this is (none for the write of an adoption).
    id: Option<u64>,
    put_acks: BTreeSet<usize>,
    put_answers: usize,
    committing: bool,
    commit_acks: BTreeSet<usize>,
    commit_answers: usize,
    commit_sent: usize,
}

#[derive(Debug, Clone)]
enum Phase {
    Adopting {
        answers: BTreeMap<usize, Option<SharedRev>>,
        asked: usize,
    },
    Fetching {
        rev: SharedRev,
    },
    Writing(Write),
    Idle,
    Done,
}

struct Ctrl {
    node: usize,
    term: u64,
    active: bool,
    phase: Phase,
    step: u64,
    next_seq: u64,
    base: Option<(SharedRev, Content)>,
    writes_left: u32,
}

#[derive(Clone, Copy)]
struct Knobs {
    n: usize,
    drop: f64,
    dup: f64,
    max_delay: u64,
    /// Adopt with fewer than a majority of answers (must break durability).
    minority_adopt: bool,
    /// Carry real documents written under node policies.
    policies: bool,
    /// With `policies`: controllers write only what they take (must break durability).
    naive: bool,
}

struct Sim {
    rng: Rng,
    k: Knobs,
    now: u64,
    order: u64,
    queue: BinaryHeap<Reverse<(u64, u64, usize)>>,
    events: Vec<Option<Event>>,
    nodes: Vec<Node>,
    ctrls: Vec<Ctrl>,
    term: u64,
    next_write: u64,
    acked: Vec<(u64, SharedRev)>,
    acked_revs: Vec<SharedRev>,
    failed: Vec<u64>,
    chaos: bool,
}

/// How long a step of a controller may take.
const TIMEOUT: u64 = 300;

impl Sim {
    fn new(seed: u64, k: Knobs) -> Self {
        Self {
            rng: Rng(seed),
            k,
            now: 0,
            order: 0,
            queue: BinaryHeap::new(),
            events: Vec::new(),
            nodes: (0..k.n)
                .map(|_| Node {
                    voter: Voter::default(),
                    states: BTreeMap::new(),
                    alive: true,
                })
                .collect(),
            ctrls: Vec::new(),
            term: 0,
            next_write: 1,
            acked: Vec::new(),
            acked_revs: Vec::new(),
            failed: Vec::new(),
            chaos: true,
        }
    }

    fn at(&mut self, delay: u64, e: Event) {
        self.order += 1;
        self.events.push(Some(e));
        self.queue.push(Reverse((
            self.now + delay,
            self.order,
            self.events.len() - 1,
        )));
    }

    fn send(&mut self, from: usize, to: usize, msg: Msg) {
        if self.chaos && self.rng.chance(self.k.drop) {
            return;
        }
        let copies = if self.chaos && self.rng.chance(self.k.dup) {
            2
        } else {
            1
        };
        for _ in 0..copies {
            let delay = 1 + self
                .rng
                .below(if self.chaos { self.k.max_delay } else { 20 });
            self.at(
                delay,
                Event::Deliver {
                    from,
                    to,
                    msg: msg.clone(),
                },
            );
        }
    }

    fn ctrl_of(&mut self, node: usize, term: u64) -> Option<usize> {
        self.ctrls
            .iter()
            .position(|c| c.node == node && c.term == term && !matches!(c.phase, Phase::Done))
    }

    /// A new controller on `node` with the next term.
    fn start_controller(&mut self, node: usize, writes: u32) {
        for c in &mut self.ctrls {
            c.active = false;
        }
        self.term += 1;
        self.ctrls.push(Ctrl {
            node,
            term: self.term,
            active: true,
            phase: Phase::Idle,
            step: 0,
            next_seq: 1,
            base: None,
            writes_left: writes,
        });
        let i = self.ctrls.len() - 1;
        self.adopt(i);
    }

    fn deadline(&mut self, i: usize) {
        self.ctrls[i].step += 1;
        let (term, step) = (self.ctrls[i].term, self.ctrls[i].step);
        self.at(TIMEOUT, Event::Deadline { term, step });
    }

    fn adopt(&mut self, i: usize) {
        if !self.ctrls[i].active {
            self.ctrls[i].phase = Phase::Done;
            return;
        }
        let (node, term) = (self.ctrls[i].node, self.ctrls[i].term);
        self.ctrls[i].phase = Phase::Adopting {
            answers: BTreeMap::new(),
            asked: self.k.n,
        };
        self.deadline(i);
        for to in 0..self.k.n {
            self.send(node, to, Msg::Adopt { term });
        }
    }

    fn write(&mut self, i: usize, content: Content, id: Option<u64>) {
        let c = &mut self.ctrls[i];
        let rev = SharedRev {
            term: c.term,
            seq: c.next_seq,
        };
        c.next_seq += 1;
        let node = c.node;
        c.phase = Phase::Writing(Write {
            rev,
            content: content.clone(),
            id,
            put_acks: BTreeSet::new(),
            put_answers: 0,
            committing: false,
            commit_acks: BTreeSet::new(),
            commit_answers: 0,
            commit_sent: 0,
        });
        self.deadline(i);
        for to in 0..self.k.n {
            self.send(
                node,
                to,
                Msg::Put {
                    rev,
                    content: content.clone(),
                },
            );
        }
    }

    /// The next thing an idle controller does.
    fn next_op(&mut self, i: usize) {
        let c = &self.ctrls[i];
        if !c.active || c.writes_left == 0 {
            self.ctrls[i].phase = if c.active { Phase::Idle } else { Phase::Done };
            return;
        }
        let mut content = c.base.as_ref().map(|b| b.1.clone()).unwrap_or_default();
        let node = c.node;
        let id = self.next_write;
        self.next_write += 1;
        content.writes.push(id);
        if self.k.policies {
            let base = content.docs.take().unwrap_or_default();
            content.docs = Some(policy_write(self.k.n, node, &base, id, self.k.naive));
        }
        self.ctrls[i].writes_left -= 1;
        self.write(i, content, Some(id));
    }

    /// The end of a write.
    fn finish_write(&mut self, i: usize, w: Write, outcome: Outcome) {
        match (w.id, outcome) {
            (Some(id), Outcome::Acked) => {
                self.acked.push((id, w.rev));
                self.acked_revs.push(w.rev);
            }
            (None, Outcome::Acked) => self.acked_revs.push(w.rev),
            (Some(id), Outcome::Failed) => self.failed.push(id),
            _ => {}
        }
        let adopted = w.id.is_none();
        if outcome == Outcome::Acked {
            self.ctrls[i].base = Some((w.rev, w.content));
            self.next_op(i);
        } else if adopted {
            self.adopt(i);
        } else {
            self.next_op(i);
        }
    }

    fn put_phase_over(&mut self, i: usize) {
        let Phase::Writing(mut w) = self.ctrls[i].phase.clone() else {
            return;
        };
        if !is_majority(w.put_acks.len(), self.k.n) {
            self.finish_write(i, w, Outcome::Failed);
            return;
        }
        w.committing = true;
        w.commit_sent = w.put_acks.len();
        let (node, rev) = (self.ctrls[i].node, w.rev);
        let ackers: Vec<usize> = w.put_acks.iter().copied().collect();
        self.ctrls[i].phase = Phase::Writing(w);
        self.deadline(i);
        for to in ackers {
            self.send(node, to, Msg::Commit { rev });
        }
    }

    fn commit_phase_over(&mut self, i: usize) {
        let Phase::Writing(w) = self.ctrls[i].phase.clone() else {
            return;
        };
        let outcome = if is_majority(w.commit_acks.len(), self.k.n) {
            Outcome::Acked
        } else {
            Outcome::Unknown
        };
        self.finish_write(i, w, outcome);
    }

    fn adopt_over(&mut self, i: usize) {
        let Phase::Adopting { answers, .. } = self.ctrls[i].phase.clone() else {
            return;
        };
        let enough = if self.k.minority_adopt {
            !answers.is_empty()
        } else {
            is_majority(answers.len(), self.k.n)
        };
        if !enough {
            self.adopt(i);
            return;
        }
        let newest = answers
            .iter()
            .filter_map(|(id, c)| c.map(|c| (c, *id)))
            .max_by_key(|(c, _)| *c);
        match newest {
            None => {
                // Nothing committed anywhere: seed an empty state.
                self.write(i, Content::default(), None);
            }
            Some((rev, holder)) => {
                let (node, term) = (self.ctrls[i].node, self.ctrls[i].term);
                self.ctrls[i].phase = Phase::Fetching { rev };
                self.deadline(i);
                self.send(node, holder, Msg::Fetch { term, rev });
            }
        }
    }

    fn deliver(&mut self, from: usize, to: usize, msg: Msg) {
        if !self.nodes[to].alive {
            return;
        }
        match msg {
            // ---- candidate side (the real voter) ----
            Msg::Put { rev, content } => {
                let ok = self.nodes[to].voter.on_put(rev, &from.to_string()).is_ok();
                if ok {
                    self.nodes[to].states.insert(rev, content);
                }
                self.send(to, from, Msg::PutAck { rev, ok });
            }
            Msg::Commit { rev } => {
                let ok = self.nodes[to]
                    .voter
                    .on_commit(rev, &from.to_string())
                    .is_ok();
                let pruned = self.nodes[to].voter.prune();
                for r in pruned {
                    self.nodes[to].states.remove(&r);
                }
                self.send(to, from, Msg::CommitAck { rev, ok });
            }
            Msg::Adopt { term } => {
                let committed = self.nodes[to].voter.on_adopt(term, &from.to_string()).ok();
                self.send(to, from, Msg::AdoptAck { term, committed });
            }
            Msg::Fetch { term, rev } => {
                let content = self.nodes[to].states.get(&rev).cloned();
                self.send(to, from, Msg::FetchAck { term, rev, content });
            }
            // ---- controller side ----
            Msg::PutAck { rev, ok } => {
                let Some(i) = self.ctrl_of(to, rev.term) else {
                    return;
                };
                let Phase::Writing(w) = &mut self.ctrls[i].phase else {
                    return;
                };
                if w.rev != rev || w.committing {
                    return;
                }
                w.put_answers += 1;
                if ok {
                    w.put_acks.insert(from);
                }
                if w.put_answers >= self.k.n {
                    self.put_phase_over(i);
                }
            }
            Msg::CommitAck { rev, ok } => {
                let Some(i) = self.ctrl_of(to, rev.term) else {
                    return;
                };
                let Phase::Writing(w) = &mut self.ctrls[i].phase else {
                    return;
                };
                if w.rev != rev || !w.committing {
                    return;
                }
                w.commit_answers += 1;
                if ok {
                    w.commit_acks.insert(from);
                }
                if w.commit_answers >= w.commit_sent {
                    self.commit_phase_over(i);
                }
            }
            Msg::AdoptAck { term, committed } => {
                let Some(i) = self.ctrl_of(to, term) else {
                    return;
                };
                let n = self.k.n;
                let Phase::Adopting { answers, asked } = &mut self.ctrls[i].phase else {
                    return;
                };
                if let Some(c) = committed {
                    answers.insert(from, c);
                }
                *asked -= 1;
                if *asked == 0 || answers.len() >= n {
                    self.adopt_over(i);
                }
            }
            Msg::FetchAck { term, rev, content } => {
                let Some(i) = self.ctrl_of(to, term) else {
                    return;
                };
                let Phase::Fetching { rev: want } = self.ctrls[i].phase else {
                    return;
                };
                if want != rev {
                    return;
                }
                match content {
                    Some(content) => self.write(i, content, None),
                    None => self.adopt(i),
                }
            }
        }
    }

    fn on_deadline(&mut self, term: u64, step: u64) {
        let Some(i) = self.ctrls.iter().position(|c| c.term == term) else {
            return;
        };
        if self.ctrls[i].step != step {
            return;
        }
        match self.ctrls[i].phase.clone() {
            Phase::Adopting { .. } => self.adopt_over(i),
            Phase::Fetching { .. } => self.adopt(i),
            Phase::Writing(w) if w.committing => self.commit_phase_over(i),
            Phase::Writing(_) => self.put_phase_over(i),
            Phase::Idle | Phase::Done => {}
        }
    }

    fn on_chaos(&mut self) {
        if !self.chaos {
            return;
        }
        let r = self.rng.below(10);
        match r {
            // A candidate crashes or comes back (its files survive).
            0..=2 => {
                let v = self.rng.below(self.k.n as u64) as usize;
                self.nodes[v].alive = !self.nodes[v].alive;
                if !self.nodes[v].alive {
                    // A crashed controller stops at once.
                    for c in &mut self.ctrls {
                        if c.node == v {
                            if let Phase::Writing(w) = &c.phase
                                && let Some(id) = w.id
                                && !w.committing
                            {
                                // Its put never got a commit: it can never take effect.
                                self.failed.push(id);
                            }
                            c.active = false;
                            c.phase = Phase::Done;
                        }
                    }
                }
            }
            // A new controller takes over (the old one loses its term and finishes its write).
            3..=5 => {
                let alive: Vec<usize> = (0..self.k.n).filter(|&v| self.nodes[v].alive).collect();
                if !alive.is_empty() {
                    let node = alive[self.rng.below(alive.len() as u64) as usize];
                    let writes = 1 + self.rng.below(4) as u32;
                    self.start_controller(node, writes);
                }
            }
            _ => {}
        }
        let delay = 50 + self.rng.below(400);
        self.at(delay, Event::Chaos);
    }

    fn run_until(&mut self, end: u64) {
        while let Some(Reverse((t, _, idx))) = self.queue.peek().copied() {
            if t > end {
                break;
            }
            self.queue.pop();
            self.now = t;
            let Some(e) = self.events[idx].take() else {
                continue;
            };
            match e {
                Event::Deliver { from, to, msg } => self.deliver(from, to, msg),
                Event::Deadline { term, step } => self.on_deadline(term, step),
                Event::Chaos => self.on_chaos(),
            }
        }
        self.now = end;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Acked,
    Failed,
    Unknown,
}

/// Runs one schedule; `Err` describes a broken check.
fn schedule(seed: u64, k: Knobs) -> Result<(), String> {
    let mut sim = Sim::new(seed, k);
    sim.start_controller(0, 3);
    sim.at(10, Event::Chaos);
    let chaos_end = 3_000 + sim.rng.below(6_000);
    sim.run_until(chaos_end);
    // Calm: everything alive, no loss; the messages in flight still arrive.
    sim.chaos = false;
    for n in &mut sim.nodes {
        n.alive = true;
    }
    sim.run_until(chaos_end + 2_000);
    let node = sim.rng.below(k.n as u64) as usize;
    sim.start_controller(node, 0);
    let final_term = sim.term;
    sim.run_until(chaos_end + 30_000);
    let fin = sim
        .ctrls
        .iter()
        .find(|c| c.term == final_term)
        .and_then(|c| c.base.clone())
        .ok_or_else(|| format!("seed {seed}: the final controller did not adopt"))?;
    for (id, rev) in &sim.acked {
        if !fin.1.contains(id) {
            return Err(format!(
                "seed {seed}: acknowledged write {id} ({rev}) is lost; final {} holds {:?}",
                fin.0, fin.1.writes
            ));
        }
    }
    if k.policies {
        let streams = doc_streams(&fin.1.docs.clone().unwrap_or_default());
        for (id, rev) in &sim.acked {
            if !streams.iter().any(|(s, _)| *s == format!("w{id}")) {
                return Err(format!(
                    "seed {seed}: the stream of acknowledged write {id} ({rev}) is not in the final documents {streams:?}"
                ));
            }
        }
        for id in &sim.failed {
            if streams.iter().any(|(s, _)| *s == format!("w{id}")) {
                return Err(format!(
                    "seed {seed}: the stream of failed write {id} is in the final documents"
                ));
            }
        }
        if let Some((s, path)) = streams.iter().find(|(_, p)| p.starts_with("/own-")) {
            return Err(format!(
                "seed {seed}: the inputs {path} a controller kept for itself reached stream {s}"
            ));
        }
    }
    for id in &sim.failed {
        if fin.1.contains(id) {
            return Err(format!(
                "seed {seed}: failed write {id} took effect; final {} holds {:?}",
                fin.0, fin.1.writes
            ));
        }
    }
    if let Some(max) = sim.acked_revs.iter().max()
        && *max > fin.0
    {
        return Err(format!(
            "seed {seed}: final revision {} is older than acknowledged {max}",
            fin.0
        ));
    }
    Ok(())
}

fn knobs(seed: u64, minority_adopt: bool) -> Knobs {
    let mut r = Rng(seed ^ 0xA5A5_A5A5);
    Knobs {
        n: if r.chance(0.5) { 3 } else { 5 },
        drop: [0.0, 0.05, 0.2, 0.4][r.below(4) as usize],
        dup: [0.0, 0.05, 0.2][r.below(3) as usize],
        max_delay: [10, 100, 600][r.below(3) as usize],
        minority_adopt,
        policies: false,
        naive: false,
    }
}

fn policy_knobs(seed: u64, naive: bool) -> Knobs {
    Knobs {
        policies: true,
        naive,
        ..knobs(seed, false)
    }
}

#[test]
fn writes_of_controllers_that_take_less_survive_every_failover_schedule() {
    for seed in 0..400u64 {
        let k = policy_knobs(seed, false);
        if let Err(e) = schedule(seed, k) {
            panic!(
                "{e} (n {}, drop {}, dup {}, delay {})",
                k.n, k.drop, k.dup, k.max_delay
            );
        }
    }
}

#[test]
fn a_controller_that_writes_only_what_it_takes_loses_writes() {
    let broken = (0..400u64)
        .filter(|&seed| schedule(seed, policy_knobs(seed, true)).is_err())
        .count();
    assert!(broken > 0, "the checks never fail: they test nothing");
}

#[test]
fn acknowledged_writes_survive_every_failover_schedule() {
    let mut acked = 0;
    for seed in 0..3000u64 {
        let k = knobs(seed, false);
        if let Err(e) = schedule(seed, k) {
            panic!(
                "{e} (n {}, drop {}, dup {}, delay {})",
                k.n, k.drop, k.dup, k.max_delay
            );
        }
        acked += 1;
    }
    assert_eq!(acked, 3000);
}

#[test]
fn adopting_from_a_minority_loses_acknowledged_writes() {
    let broken = (0..3000u64)
        .filter(|&seed| schedule(seed, knobs(seed, true)).is_err())
        .count();
    assert!(broken > 0, "the checks never fail: they test nothing");
}

#[test]
fn the_schedules_acknowledge_and_fail_writes() {
    // The schedules are not trivial: writes are acknowledged, fail and stay unknown.
    let (mut acked, mut failed) = (0, 0);
    for seed in 0..300u64 {
        let mut sim = Sim::new(seed, knobs(seed, false));
        sim.start_controller(0, 3);
        sim.at(10, Event::Chaos);
        sim.run_until(6_000);
        acked += sim.acked.len();
        failed += sim.failed.len();
    }
    assert!(acked > 100 && failed > 10, "acked {acked}, failed {failed}");
}
