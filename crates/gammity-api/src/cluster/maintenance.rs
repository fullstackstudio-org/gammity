//! Maintenance of a node, as the other nodes carry it out: the streams of this node whose
//! input pulls from a node in maintenance move to their next input, make-before-break.
//!
//! A node in maintenance is a draining node (`POST /api/v1/cluster/nodes/{id}/drain`; one
//! flag, one concept): the controller moves its scheduler jobs away, and every other node
//! runs this coordinator once a second over its own streams:
//!
//! - An input is **sourced from** a node in maintenance when the link pulls it from that node
//!   now, or, while it does not run, when every node its `from` names is in maintenance or
//!   not up (and it names no link upstream).
//! - Such inputs are marked *avoided* on the stream's failover controller
//!   ([`gammity_core::BackupHandle::set_avoided`]). The controller starts the next input in
//!   priority order, waits until it delivers clean, switches, then stops the old input; it does
//!   not choose an avoided input again while another one can serve. See
//!   [`gammity_core::stream::backup`].
//! - **Calm**: at most [`MAX_MOVING`] streams of a node move at the same time; the others wait
//!   their turn (still on the node in maintenance, nothing is cut off). A move that has not
//!   happened after [`MOVE_TIMEOUT`] (no other input turned healthy) frees its slot and is
//!   reported as `no_healthy_input`; it still moves as soon as an input turns healthy.
//! - A stream without another input stays on the node in maintenance (`no_other_input`), as
//!   does one whose input was selected by hand (`manual`).
//! - **After maintenance** the marks are lifted for at most [`CLEAR_PER_STEP`] streams per
//!   second, so the streams do not all return at once; the usual return rules of the failover
//!   (`return_after`, a strictly higher priority) apply from then on.
//!
//! The coordinator also reports, for every node its streams pull from, how many would move
//! (the preview of the Maintenance button), are moving and moved, and which cannot
//! ([`PullsFrom`] in the status document); the API merges the reports of all nodes.
//!
//! [`Coordinator::step`] is pure (facts in, marks and report out); the driver in the cluster
//! service gathers the facts and applies the marks.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::dto::{BlockedStream, PullsFrom};

/// Streams of one node that move at the same time.
pub const MAX_MOVING: usize = 2;
/// Streams per step (one second) whose marks are lifted after maintenance.
pub const CLEAR_PER_STEP: usize = 2;
/// How long a move may take before it is reported as `no_healthy_input`.
pub const MOVE_TIMEOUT: Duration = Duration::from_secs(30);
/// Most blocked streams listed per node.
const MAX_BLOCKED: usize = 100;

/// One input of a stream, as the coordinator sees it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InputFacts {
    /// Input id.
    pub id: String,
    /// Enabled in the config.
    pub enabled: bool,
    /// The node (or link upstream) the input pulls from now.
    pub provider: Option<String>,
    /// The cluster nodes its `from` names (groups replaced by their members, without this
    /// node); empty for an input that is not a `gammity` input.
    pub nodes: Vec<String>,
    /// It can also be served by something that is not a cluster node (a link upstream, an
    /// inline URL, or any other input type).
    pub others: bool,
}

/// One stream of this node.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StreamFacts {
    /// Stream id.
    pub id: String,
    /// Its inputs, in config order.
    pub inputs: Vec<InputFacts>,
    /// The input its failover controller chose.
    pub active: Option<String>,
    /// The input selected by hand.
    pub manual: Option<String>,
    /// The inputs avoided now.
    pub avoided: BTreeSet<String>,
}

/// What a step decided.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
    /// New avoided sets, per stream (only the ones that change).
    pub set: Vec<(String, BTreeSet<String>)>,
    /// Per node pulled from: the report of the status document.
    pub report: BTreeMap<String, PullsFrom>,
}

/// The state kept between steps.
#[derive(Debug, Default)]
pub struct Coordinator {
    /// Streams moving now: the node they move off and since when.
    moving: BTreeMap<String, (String, Instant)>,
    /// Streams whose move took longer than [`MOVE_TIMEOUT`].
    timed_out: BTreeSet<String>,
    /// Per node in maintenance: the streams seen on it during its maintenance.
    seen_on: BTreeMap<String, BTreeSet<String>>,
    /// The node an avoided input was pulling from when it was avoided.
    attributed: BTreeMap<(String, String), String>,
}

/// Whether `input` is sourced from a node of `maint` (see the module docs).
fn sourced_from(input: &InputFacts, maint: &BTreeSet<String>, up: &impl Fn(&str) -> bool) -> bool {
    if !input.enabled {
        return false;
    }
    match &input.provider {
        Some(p) => maint.contains(p),
        None => {
            !input.others
                && input.nodes.iter().any(|n| maint.contains(n))
                && input.nodes.iter().all(|n| maint.contains(n) || !up(n))
        }
    }
}

impl Coordinator {
    /// One step at `now` over `streams`, with `maint` the nodes in maintenance and `up`
    /// telling whether a node is up.
    #[allow(clippy::too_many_lines)]
    pub fn step(
        &mut self,
        streams: &[StreamFacts],
        maint: &BTreeSet<String>,
        up: impl Fn(&str) -> bool,
        now: Instant,
    ) -> Plan {
        let mut plan = Plan::default();
        // Forget what belongs to streams that are gone or to maintenance that ended.
        let ids: BTreeSet<&str> = streams.iter().map(|s| s.id.as_str()).collect();
        self.moving
            .retain(|s, (n, _)| ids.contains(s.as_str()) && maint.contains(n));
        self.timed_out.retain(|s| ids.contains(s.as_str()));
        self.seen_on.retain(|n, _| maint.contains(n));
        self.attributed
            .retain(|(s, _), n| ids.contains(s.as_str()) && maint.contains(n));
        let mut clear_budget = CLEAR_PER_STEP;
        let mut ordered: Vec<&StreamFacts> = streams.iter().collect();
        ordered.sort_by(|a, b| a.id.cmp(&b.id));
        for s in ordered {
            let by_id = |id: &str| s.inputs.iter().find(|i| i.id == id);
            let active = s.active.as_deref().and_then(by_id);
            // The node each input sourced from maintenance pulls (or pulled) from.
            let mut wanted: BTreeSet<String> = BTreeSet::new();
            for input in &s.inputs {
                if !sourced_from(input, maint, &up) {
                    continue;
                }
                wanted.insert(input.id.clone());
                let key = (s.id.clone(), input.id.clone());
                if let Some(p) = input.provider.as_ref().filter(|p| maint.contains(*p)) {
                    self.attributed.insert(key, p.clone());
                } else if !self.attributed.contains_key(&key)
                    && let Some(n) = input.nodes.iter().find(|n| maint.contains(*n))
                {
                    self.attributed.insert(key, n.clone());
                }
            }
            let node_of = |input: &str| {
                self.attributed
                    .get(&(s.id.clone(), input.to_owned()))
                    .cloned()
            };
            let on_maint = active.filter(|a| wanted.contains(&a.id));
            let candidates = |avoid: &BTreeSet<String>| {
                s.inputs
                    .iter()
                    .filter(|i| i.enabled && !avoid.contains(&i.id))
                    .filter(|i| Some(i.id.as_str()) != s.active.as_deref())
                    .count()
            };
            // A move starts only while a slot is free.
            let starting = on_maint.is_some_and(|a| !s.avoided.contains(&a.id));
            let has_candidate = candidates(&wanted) > 0;
            let mut next = wanted.clone();
            if starting
                && has_candidate
                && s.manual.is_none()
                && self.moving.len() >= MAX_MOVING
                && let Some(a) = on_maint
            {
                next.remove(&a.id);
            }
            // Lifting marks after maintenance: a few streams per step.
            if !s.avoided.is_subset(&next) {
                if clear_budget > 0 {
                    clear_budget -= 1;
                } else {
                    next.extend(s.avoided.iter().cloned());
                }
            }
            // Moving: the active input is avoided and something else can serve.
            let moving_now = on_maint
                .filter(|a| next.contains(&a.id) && has_candidate && s.manual.is_none())
                .map(|a| node_of(&a.id).unwrap_or_default());
            match moving_now {
                Some(node) if !self.timed_out.contains(&s.id) => {
                    let since = self.moving.entry(s.id.clone()).or_insert((node, now)).1;
                    if now.saturating_duration_since(since) >= MOVE_TIMEOUT {
                        self.moving.remove(&s.id);
                        self.timed_out.insert(s.id.clone());
                    }
                }
                Some(_) => {}
                None => {
                    self.moving.remove(&s.id);
                    self.timed_out.remove(&s.id);
                }
            }
            if next != s.avoided {
                plan.set.push((s.id.clone(), next));
            }
            // The report: per node the active input pulls from.
            if let Some(a) = active
                && let Some(p) = &a.provider
            {
                let entry = plan.report.entry(p.clone()).or_default();
                entry.on_node += 1;
                let mut with_p = maint.clone();
                with_p.insert(p.clone());
                let blocked_by_p: BTreeSet<String> = s
                    .inputs
                    .iter()
                    .filter(|i| sourced_from(i, &with_p, &up) || i.id == a.id)
                    .map(|i| i.id.clone())
                    .collect();
                if candidates(&blocked_by_p) > 0 && s.manual.is_none() {
                    entry.movable += 1;
                }
                if maint.contains(p) {
                    self.seen_on
                        .entry(p.clone())
                        .or_default()
                        .insert(s.id.clone());
                    let reason = if s.manual.is_some() {
                        Some("manual")
                    } else if !has_candidate {
                        Some("no_other_input")
                    } else if self.timed_out.contains(&s.id) {
                        Some("no_healthy_input")
                    } else {
                        None
                    };
                    if self.moving.contains_key(&s.id) {
                        entry.moving += 1;
                    }
                    if let Some(reason) = reason
                        && entry.blocked.len() < MAX_BLOCKED
                    {
                        entry.blocked.push(BlockedStream {
                            node: String::new(),
                            stream: s.id.clone(),
                            reason: reason.to_owned(),
                        });
                    }
                }
            }
        }
        // Moved: seen on a node in maintenance, on another input now.
        for (node, seen) in &self.seen_on {
            let still: BTreeSet<&str> = streams
                .iter()
                .filter(|s| {
                    s.active
                        .as_deref()
                        .and_then(|a| s.inputs.iter().find(|i| i.id == a))
                        .and_then(|i| i.provider.as_deref())
                        == Some(node.as_str())
                })
                .map(|s| s.id.as_str())
                .collect();
            let moved = seen.iter().filter(|s| !still.contains(s.as_str())).count();
            if moved > 0 {
                plan.report.entry(node.clone()).or_default().moved =
                    u32::try_from(moved).unwrap_or(u32::MAX);
            }
        }
        plan
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gammity(id: &str, provider: Option<&str>, nodes: &[&str]) -> InputFacts {
        InputFacts {
            id: id.to_owned(),
            enabled: true,
            provider: provider.map(str::to_owned),
            nodes: nodes.iter().map(|n| (*n).to_owned()).collect(),
            others: false,
        }
    }

    fn udp(id: &str) -> InputFacts {
        InputFacts {
            id: id.to_owned(),
            enabled: true,
            provider: None,
            nodes: Vec::new(),
            others: true,
        }
    }

    fn stream(id: &str, inputs: Vec<InputFacts>, active: &str) -> StreamFacts {
        StreamFacts {
            id: id.to_owned(),
            inputs,
            active: Some(active.to_owned()),
            manual: None,
            avoided: BTreeSet::new(),
        }
    }

    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|s| (*s).to_owned()).collect()
    }

    /// Applies a plan to the facts, as the stream would.
    fn apply(streams: &mut [StreamFacts], plan: &Plan) {
        for (id, avoid) in &plan.set {
            if let Some(s) = streams.iter_mut().find(|s| s.id == *id) {
                s.avoided.clone_from(avoid);
            }
        }
    }

    #[test]
    fn before_maintenance_it_reports_what_would_move() {
        let streams = vec![
            stream("a", vec![gammity("m", Some("n1"), &["n1"]), udp("b")], "m"),
            stream("b", vec![gammity("m", Some("n1"), &["n1"])], "m"),
            stream("c", vec![gammity("m", Some("n2"), &["n2"]), udp("b")], "m"),
            // Its backup also comes from n1: it cannot move off n1.
            stream(
                "d",
                vec![
                    gammity("m", Some("n1"), &["n1"]),
                    gammity("x", None, &["n1"]),
                ],
                "m",
            ),
        ];
        let mut c = Coordinator::default();
        let plan = c.step(&streams, &BTreeSet::new(), |_| true, Instant::now());
        assert!(
            plan.set.is_empty(),
            "nothing in maintenance: nothing changes"
        );
        let n1 = &plan.report["n1"];
        assert_eq!((n1.on_node, n1.movable, n1.moved), (3, 1, 0));
        assert!(
            n1.blocked.is_empty(),
            "blocked is only listed in maintenance"
        );
        assert_eq!(plan.report["n2"].movable, 1);
    }

    #[test]
    fn streams_move_a_few_at_a_time_and_report_progress() {
        let mut streams: Vec<StreamFacts> = (0..5)
            .map(|i| {
                stream(
                    &format!("s{i}"),
                    vec![gammity("m", Some("n1"), &["n1"]), udp("b")],
                    "m",
                )
            })
            .collect();
        streams.push(stream("solo", vec![gammity("m", Some("n1"), &["n1"])], "m"));
        let maint = set(&["n1"]);
        let mut c = Coordinator::default();
        let t0 = Instant::now();
        let plan = c.step(&streams, &maint, |_| true, t0);
        // Two moves start; the stream without another input is marked but stays.
        let started: Vec<&str> = plan
            .set
            .iter()
            .filter(|(_, a)| a.contains("m"))
            .map(|(s, _)| s.as_str())
            .collect();
        assert_eq!(started, vec!["s0", "s1", "solo"]);
        let r = &plan.report["n1"];
        assert_eq!((r.on_node, r.moving, r.moved), (6, 2, 0));
        assert_eq!(r.blocked.len(), 1);
        assert_eq!(
            (r.blocked[0].stream.as_str(), r.blocked[0].reason.as_str()),
            ("solo", "no_other_input")
        );
        apply(&mut streams, &plan);
        // s0 switched to its backup; the old input stopped.
        streams[0].active = Some("b".to_owned());
        streams[0].inputs[0].provider = None;
        let plan = c.step(&streams, &maint, |_| true, t0 + Duration::from_secs(1));
        apply(&mut streams, &plan);
        assert_eq!(
            plan.set.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(),
            vec!["s2"],
            "the free slot goes to the next stream; s0 keeps its mark"
        );
        assert!(
            streams[0].avoided.contains("m"),
            "n1 is still in maintenance"
        );
        let r = &plan.report["n1"];
        assert_eq!((r.on_node, r.moving, r.moved), (5, 2, 1));
        // s1 never finds a healthy input: after the timeout its slot frees up.
        let plan = c.step(
            &streams,
            &maint,
            |_| true,
            t0 + MOVE_TIMEOUT + Duration::from_secs(1),
        );
        let r = &plan.report["n1"];
        assert!(
            r.blocked
                .iter()
                .any(|b| b.stream == "s1" && b.reason == "no_healthy_input"),
            "{r:?}"
        );
    }

    #[test]
    fn after_maintenance_the_marks_are_lifted_a_few_at_a_time() {
        let mut streams: Vec<StreamFacts> = (0..5)
            .map(|i| {
                let mut s = stream(
                    &format!("s{i}"),
                    vec![gammity("m", None, &["n1"]), udp("b")],
                    "b",
                );
                s.avoided = set(&["m"]);
                s
            })
            .collect();
        let mut c = Coordinator::default();
        let t0 = Instant::now();
        // Still in maintenance: the marks stay.
        let plan = c.step(&streams, &set(&["n1"]), |_| true, t0);
        assert!(plan.set.is_empty());
        let mut lifted = Vec::new();
        for k in 0..3 {
            let plan = c.step(
                &streams,
                &BTreeSet::new(),
                |_| true,
                t0 + Duration::from_secs(k),
            );
            assert!(plan.set.len() <= CLEAR_PER_STEP, "{plan:?}");
            lifted.extend(plan.set.iter().map(|(s, _)| s.clone()));
            apply(&mut streams, &plan);
        }
        assert_eq!(lifted, vec!["s0", "s1", "s2", "s3", "s4"]);
        assert!(streams.iter().all(|s| s.avoided.is_empty()));
    }

    #[test]
    fn an_input_with_another_usable_node_is_not_avoided_once_stopped() {
        // Pulled from n1 (in maintenance) while n2 also has it: avoided while it pulls from
        // n1; once stopped it may run again (it will pull from n2), unless n2 is down.
        let mut s = stream(
            "a",
            vec![gammity("m", Some("n1"), &["n1", "n2"]), udp("b")],
            "m",
        );
        let maint = set(&["n1"]);
        let mut c = Coordinator::default();
        let now = Instant::now();
        let plan = c.step(std::slice::from_ref(&s), &maint, |_| true, now);
        assert_eq!(plan.set, vec![("a".to_owned(), set(&["m"]))]);
        s.avoided = set(&["m"]);
        s.active = Some("b".to_owned());
        s.inputs[0].provider = None;
        let plan = c.step(std::slice::from_ref(&s), &maint, |_| true, now);
        assert_eq!(plan.set, vec![("a".to_owned(), BTreeSet::new())]);
        let plan = c.step(std::slice::from_ref(&s), &maint, |n| n != "n2", now);
        assert!(plan.set.is_empty(), "n2 down: the mark stays");
    }

    #[test]
    fn a_manual_selection_is_left_alone() {
        let mut s = stream("a", vec![gammity("m", Some("n1"), &["n1"]), udp("b")], "m");
        s.manual = Some("m".to_owned());
        let mut c = Coordinator::default();
        let plan = c.step(&[s], &set(&["n1"]), |_| true, Instant::now());
        let r = &plan.report["n1"];
        assert_eq!(r.moving, 0);
        assert_eq!(r.blocked[0].reason, "manual");
    }
}
