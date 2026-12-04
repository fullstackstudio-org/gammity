//! The assignment table (AD-49, task 15.6): which node runs which job, with a generation per
//! assignment, plus the jobs that wait and why. The controller makes it (persisted nowhere:
//! a new controller rebuilds it from what the nodes report, [`super::scheduler::adopt`]) and
//! every node fetches it when the `(term, generation)` the controller advertises moves.
//!
//! Generations: the table's `generation` grows with every change; an entry's `generation`
//! is the table generation in which the job got its current node, so it changes exactly
//! when the job moves. [`moved`] lists those jobs between two tables: the hook a provider
//! resolver uses to switch provider at once when a job it reads from moves.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Why a job waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingCode {
    /// Its group does not exist or has no members.
    NoGroup,
    /// No member of its group can take it now (down, draining, missing an adapter, another
    /// zone, or already holding a replica of the same archive).
    NoCandidates,
    /// Members could take it, but none has the capacity.
    NoCapacity,
    /// An exclusive job whose old node still runs it: it is placed once that node reported
    /// that it stopped.
    Stopping,
    /// An exclusive job whose old node stopped answering: it is placed once that node must
    /// have fenced it itself (`lease_ms` plus a margin after it was last seen).
    Fencing,
}

impl PendingCode {
    /// The name in the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoGroup => "no_group",
            Self::NoCandidates => "no_candidates",
            Self::NoCapacity => "no_capacity",
            Self::Stopping => "stopping",
            Self::Fencing => "fencing",
        }
    }

    /// Whether the job waits because the cluster cannot take it (worth an alert), not only
    /// for a handover in progress.
    #[must_use]
    pub fn unplaced(self) -> bool {
        matches!(self, Self::NoGroup | Self::NoCandidates | Self::NoCapacity)
    }
}

/// The node of one job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The node that runs the job.
    pub node: String,
    /// The table generation in which the job got this node.
    pub generation: u64,
    /// While a non-exclusive job moves (make-before-break): the old node, which keeps
    /// running it until the new one is on air.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover_from: Option<String>,
    /// Two copies of the job must never run (tuner, push output, Simulcrypt): a node runs it
    /// only while it hears from a controller that sees it (AD-49).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exclusive: bool,
    /// When the job got this node (the controller's clock).
    pub since_ms: u64,
    /// Since when the node reports this exclusive job as `fenced` (the controller's clock):
    /// a node that answers but keeps it fenced for `fence_ms` loses it (AD-49).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fenced_since_ms: Option<u64>,
    /// Why the job got this node (absent: adopted by a new controller, or a table of an
    /// older version). A job an operator moved by hand stays where it was put.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<super::scheduler::MoveCause>,
}

/// A job that is not assigned, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    /// Why.
    pub code: PendingCode,
    /// The same for people.
    pub message: String,
    /// For `stopping` and `fencing`: the node that may still run the job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// For `stopping`: the table generation that took the job from `node`; the node must
    /// have applied it (and not report the job) before the job is placed again.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub after_generation: u64,
    /// For a job on its way to a chosen node (a drain or a manual move of an exclusive job):
    /// that node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Since when it waits for this reason (the controller's clock).
    pub since_ms: u64,
}

impl Pending {
    /// Whether `other` waits for the same thing: code, node and target. The message and the
    /// times are not compared, so they never bump the table's generation.
    #[must_use]
    pub fn same(&self, other: &Self) -> bool {
        self.code == other.code
            && self.node == other.node
            && self.target == other.target
            && self.after_generation == other.after_generation
    }
}

/// Whether two pending maps wait for the same things ([`Pending::same`]).
#[must_use]
pub fn same_pending(a: &BTreeMap<String, Pending>, b: &BTreeMap<String, Pending>) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|((ka, pa), (kb, pb))| ka == kb && pa.same(pb))
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "the signature serde's skip_serializing_if needs"
)]
fn is_zero(v: &u64) -> bool {
    *v == 0
}

/// The assignment table.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Table {
    /// The term of the controller that made it (0: none yet).
    pub term: u64,
    /// Grows with every change.
    pub generation: u64,
    /// The assigned jobs, by job id.
    pub entries: BTreeMap<String, Entry>,
    /// The jobs that wait, by job id.
    pub pending: BTreeMap<String, Pending>,
}

impl Table {
    /// `(term, generation)`: a node takes a table only when this is higher than its own.
    #[must_use]
    pub fn version(&self) -> (u64, u64) {
        (self.term, self.generation)
    }

    /// The jobs `node` runs by this table: those assigned to it and those it hands over
    /// (`true`), by job id.
    pub fn jobs_of<'a>(
        &'a self,
        node: &'a str,
    ) -> impl Iterator<Item = (&'a str, &'a Entry, bool)> {
        self.entries.iter().filter_map(move |(id, e)| {
            if e.node == node {
                Some((id.as_str(), e, false))
            } else if e.handover_from.as_deref() == Some(node) {
                Some((id.as_str(), e, true))
            } else {
                None
            }
        })
    }

    /// Whether `node` runs `job` by this table.
    #[must_use]
    pub fn runs(&self, node: &str, job: &str) -> bool {
        self.entries
            .get(job)
            .is_some_and(|e| e.node == node || e.handover_from.as_deref() == Some(node))
    }
}

/// The jobs whose node changed from `old` to `new` (moved, newly assigned, or no longer
/// assigned), sorted. A consumer that reads a job's output from its node switches at once
/// for these.
#[must_use]
pub fn moved(old: &Table, new: &Table) -> Vec<String> {
    let mut out: Vec<String> = new
        .entries
        .iter()
        .filter(|(id, e)| {
            old.entries
                .get(*id)
                .is_none_or(|o| o.node != e.node || o.generation != e.generation)
        })
        .map(|(id, _)| id.clone())
        .chain(
            old.entries
                .keys()
                .filter(|id| !new.entries.contains_key(*id))
                .cloned(),
        )
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(node: &str, generation: u64) -> Entry {
        Entry {
            node: node.to_owned(),
            generation,
            handover_from: None,
            exclusive: false,
            since_ms: 0,
            fenced_since_ms: None,
            cause: None,
        }
    }

    #[test]
    fn moved_lists_changed_new_and_dropped_jobs() {
        let mut old = Table::default();
        old.entries.insert("a".into(), entry("n1", 1));
        old.entries.insert("b".into(), entry("n1", 1));
        old.entries.insert("c".into(), entry("n2", 1));
        let mut new = old.clone();
        new.entries.insert("a".into(), entry("n2", 2));
        new.entries.remove("b");
        new.entries.insert("d".into(), entry("n2", 2));
        assert_eq!(moved(&old, &new), ["a", "b", "d"]);
        assert!(moved(&new, &new).is_empty());
    }

    #[test]
    fn a_handover_runs_on_both_nodes() {
        let mut t = Table::default();
        let mut e = entry("n2", 3);
        e.handover_from = Some("n1".into());
        t.entries.insert("ingest:s".into(), e);
        assert!(t.runs("n1", "ingest:s") && t.runs("n2", "ingest:s"));
        assert!(!t.runs("n3", "ingest:s"));
        let of: Vec<_> = t.jobs_of("n1").map(|(id, _, h)| (id, h)).collect();
        assert_eq!(of, [("ingest:s", true)]);
    }
}
