//! Controller election by lease (AD-44, task 15.2), as a pure state machine over messages
//! and timer ticks: no I/O, no clock, no randomness of its own (a seeded generator), so it
//! can be model-tested (the simulation in `election_sim.rs`). The driver ([`super::controller`]) feeds
//! it local monotonic milliseconds, delivers its messages over the signed peer transport and
//! persists its [`TermRecord`] before it sends anything that depends on it.
//!
//! # Protocol
//!
//! The nodes with the `controller` role are the candidates (1, 3 or 5). Every candidate is
//! also a voter. A voter keeps one [`TermRecord`] (the highest term it granted and to whom,
//! persisted) and, in memory, the lease it gave with that grant.
//!
//! - A candidate stands in term `t` (one more than any term it knows): it grants itself `t`,
//!   persists that, and asks every other candidate for `t` ([`AskKind::Request`]).
//! - A voter grants an ask of candidate `c` for term `t` when `t` is above its recorded term
//!   (or equal to it and recorded for `c`), the candidate list of the ask equals its own, and
//!   it holds no unexpired lease of another candidate. It persists `(t, c)` before it
//!   answers and holds a lease for `c` that starts when it answers and lasts the longer of
//!   its own and the asker's `lease_ms`.
//! - A candidate that holds grants from a majority of candidates is controller until
//!   `HOLDER_PERMILLE` of a lease after it *sent* the round that won it. It renews every
//!   [`renew_interval`] with the same term ([`AskKind::Renew`], the same rule on the voter's
//!   side), and each renewal that reaches a majority moves its validity to that round's start
//!   plus 90 % of a lease. It steps down the moment its validity runs out, or when the
//!   refusals of a round make a majority impossible.
//! - A candidate gives its round up as soon as a voter refuses it for another candidate (or
//!   for a newer term), when the refusals make a majority impossible, or after
//!   [`renew_interval`]; it then releases the grants it got ([`Release`]), so a split vote
//!   does not block the voters for a whole lease, and stands again after a random back-off.
//!
//! # Why two controllers never overlap
//!
//! Two majorities share a voter. That voter refuses every other candidate until the lease it
//! gave runs out; its lease starts when it answers, which is after the holder sent the round,
//! and lasts a full lease, while the holder counts 90 % of a lease from the send time. Only
//! local durations are compared, never timestamps of different machines, so clocks may be
//! off by any amount; their *rates* may differ by a few percent (the margin of 10 % covers
//! 1 % comfortably). A restarted voter remembers the term it granted (the file) but not the
//! lease, so it assumes the lease of its last grant to another node still runs for
//! `RESTART_PERMILLE` of its length. A grant to itself needs no such care: its own tenure
//! ended when the process did.
//!
//! Three more rules keep that argument true when the node itself misbehaves:
//!
//! - **Only durable grants are answered.** The machine remembers the last record that was
//!   written ([`Election::persisted`]); a grant whose record differs from it returns that
//!   record, and the driver must write it before the answer leaves. If the write fails, the
//!   driver puts the machine back to its state before the ask (it keeps a copy), so no grant,
//!   lease or longer lease of an unwritten record lives on in memory.
//! - **A node without a usable record waits.** A term file that is missing or was repaired by
//!   hand (it names no candidate) says nothing about the leases the node gave before. Such a
//!   node is in quarantine: it neither grants nor stands until `RESTART_PERMILLE` of the
//!   longest lease any other candidate may rely on has passed. The driver narrows that bound
//!   with the `lease_ms` the other candidates publish ([`Election::narrow_quarantine`]); a
//!   candidate it has not heard from counts with [`MAX_LEASE_MS`].
//! - **A lease never exceeds [`MAX_LEASE_MS`].** Asks with a longer lease are refused, and a
//!   controller whose `lease_ms` changes gives its term up, so the `lease_ms` it publishes
//!   always bounds the validity it relies on (any change of `lease_ms` ends a candidacy or a
//!   term: a round started with the old length must not be counted with the new one).
//!
//! The local clock must keep running while the machine is suspended (the driver uses
//! `CLOCK_BOOTTIME` on Linux): a holder whose clock stopped during a suspend would wake up
//! believing in a validity that ended long ago.
//!
//! What the safety argument does not need, and what is therefore only used for liveness: the
//! hints of the driver (whether a majority answers the heartbeat and whether some node
//! names a controller) and the random back-off.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::term::TermRecord;

/// The share of a lease, in permille, a holder counts from the send time of its round.
pub const HOLDER_PERMILLE: u64 = 900;

/// The share of a lease, in permille, a restarted voter assumes its last grant to another
/// candidate still runs.
pub const RESTART_PERMILLE: u64 = 1100;

/// Longest time between two renewals.
pub const MAX_RENEW_MS: u64 = 1000;

/// The longest lease (`cluster.lease_ms` is validated to at most this).
pub const MAX_LEASE_MS: u64 = 60_000;

/// The time between two renewals (and the most an election round may take): a third of a
/// lease, at most a second.
#[must_use]
pub fn renew_interval(lease_ms: u64) -> u64 {
    (lease_ms / 3).clamp(1, MAX_RENEW_MS)
}

/// How many candidates make a majority.
#[must_use]
pub fn majority(candidates: usize) -> usize {
    candidates / 2 + 1
}

fn permille(ms: u64, p: u64) -> u64 {
    ms.saturating_mul(p) / 1000
}

/// Who this node is and whom it elects with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// This node's id.
    pub id: String,
    /// The candidates (the nodes with the `controller` role), sorted and unique.
    pub candidates: Vec<String>,
    /// `cluster.lease_ms`.
    pub lease_ms: u64,
}

impl Settings {
    /// Settings with the candidate list sorted and deduplicated.
    #[must_use]
    pub fn new(id: &str, candidates: impl IntoIterator<Item = String>, lease_ms: u64) -> Self {
        let set: BTreeSet<String> = candidates.into_iter().collect();
        Self {
            id: id.to_owned(),
            candidates: set.into_iter().collect(),
            lease_ms: lease_ms.clamp(1, MAX_LEASE_MS),
        }
    }

    /// Whether this node is a candidate.
    #[must_use]
    pub fn is_candidate(&self) -> bool {
        self.candidates.contains(&self.id)
    }

    fn majority(&self) -> usize {
        majority(self.candidates.len())
    }

    fn others(&self) -> impl Iterator<Item = &String> {
        self.candidates.iter().filter(|c| **c != self.id)
    }
}

/// Which of the two election routes an ask came by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskKind {
    /// A candidate stands for a new term (`/cluster/v1/election/request`).
    Request,
    /// The controller renews its term (`/cluster/v1/election/renew`).
    Renew,
}

/// A candidate asks a voter for a term.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    /// Request or renewal.
    pub kind: AskKind,
    /// The asking candidate (the verified sender).
    pub candidate: String,
    /// The term asked for.
    pub term: u64,
    /// The round of the candidate, echoed in the answer.
    pub round: u64,
    /// The asker's lease length.
    pub lease_ms: u64,
    /// The asker's candidate list, sorted.
    pub candidates: Vec<String>,
}

/// Why a voter refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// The voter (or the asker) is not a candidate.
    NotCandidate,
    /// The candidate lists differ (a config change is under way).
    CandidatesDiffer,
    /// The term is lower than one the voter granted.
    StaleTerm,
    /// The voter granted this term to another candidate.
    TermTaken,
    /// The voter holds an unexpired lease of another candidate.
    Leased,
    /// The voter could not persist the grant (or cannot read its term file).
    Storage,
    /// The ask carries a lease longer than [`MAX_LEASE_MS`].
    InvalidLease,
    /// The voter lost its term file (or it was repaired) and waits until every lease it may
    /// have given before has run out.
    Quarantine,
}

impl Refusal {
    /// The name in answers and logs.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotCandidate => "not_candidate",
            Self::CandidatesDiffer => "candidates_differ",
            Self::StaleTerm => "stale_term",
            Self::TermTaken => "term_taken",
            Self::Leased => "leased",
            Self::Storage => "storage",
            Self::InvalidLease => "invalid_lease",
            Self::Quarantine => "quarantine",
        }
    }

    /// Every reason, for parsing.
    pub const ALL: [Self; 8] = [
        Self::NotCandidate,
        Self::CandidatesDiffer,
        Self::StaleTerm,
        Self::TermTaken,
        Self::Leased,
        Self::Storage,
        Self::InvalidLease,
        Self::Quarantine,
    ];

    /// The reason named `text`, if this version knows it.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.as_str() == text)
    }
}

/// A voter's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// Whether the term was granted.
    pub granted: bool,
    /// The term granted, or (refused) the voter's recorded term.
    pub term: u64,
    /// The round of the ask.
    pub round: u64,
    /// The holder of the voter's unexpired lease, when refused for it.
    pub holder: Option<String>,
    /// Why it was refused.
    pub reason: Option<Refusal>,
}

impl Answer {
    fn granted(term: u64, round: u64) -> Self {
        Self {
            granted: true,
            term,
            round,
            holder: None,
            reason: None,
        }
    }

    /// A refusal with the voter's recorded term.
    #[must_use]
    pub fn refused(term: u64, round: u64, reason: Refusal, holder: Option<String>) -> Self {
        Self {
            granted: false,
            term,
            round,
            holder,
            reason: Some(reason),
        }
    }
}

/// A candidate gives back the grants of a term it did not win or no longer holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The candidate (the verified sender).
    pub candidate: String,
    /// The term given back.
    pub term: u64,
}

/// What the driver must do, in this order. A [`Effect::Persist`] must be durable before any
/// later effect of the same batch is carried out; when it fails the driver calls
/// [`Election::abort`] and drops the rest of the batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Write the term record durably.
    Persist(TermRecord),
    /// Send an ask; its answer goes to [`Election::on_answer`].
    Ask {
        /// The voter.
        to: String,
        /// The ask (its `candidate` is this node).
        ask: Ask,
    },
    /// Send a release (best effort, no answer needed).
    Release {
        /// The voter.
        to: String,
        /// The release.
        release: Release,
    },
}

/// What the driver knows from the heartbeat; used only to decide *when* to stand, never for
/// safety.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hints {
    /// Whether a majority of candidates (this node included) answers the heartbeat.
    pub majority_reachable: bool,
    /// Whether a controller other than this node is known to be in office.
    pub controller_seen: bool,
}

/// What the heartbeat says about one other node, for [`Hints::from_peers`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerHint<'a> {
    /// The node.
    pub id: &'a str,
    /// Its last poll answered (a node that just lost the others must not count a peer its
    /// view still shows as up).
    pub answering: bool,
    /// The controller its last status names (itself, or the one it follows), only while that
    /// claim is still valid by the lease it reported: the poll time plus the remaining lease
    /// lies in the future.
    pub names: Option<&'a str>,
}

impl Hints {
    /// The hints from the heartbeat: whether a majority of candidates answers, and whether
    /// an answering node names a valid controller other than this node, first or second
    /// hand (a node cut off from the controller but not from one of its followers does not
    /// raise its term).
    #[must_use]
    pub fn from_peers<'a>(
        settings: &Settings,
        peers: impl IntoIterator<Item = PeerHint<'a>>,
    ) -> Self {
        let mut reachable = usize::from(settings.is_candidate());
        let mut controller_seen = false;
        for p in peers {
            if !p.answering || p.id == settings.id {
                continue;
            }
            if settings.candidates.iter().any(|c| c == p.id) {
                reachable += 1;
            }
            controller_seen |= p.names.is_some_and(|c| c != settings.id);
        }
        Self {
            majority_reachable: reachable >= settings.majority(),
            controller_seen,
        }
    }
}

/// The longest lease, in ms, the other candidates may rely on: what each of them publishes
/// (`known`), [`MAX_LEASE_MS`] for one that has not been heard from, and at least this
/// node's own `lease_ms`. Bounds the quarantine of a node without a usable term record.
#[must_use]
pub fn quarantine_bound(settings: &Settings, known: impl Fn(&str) -> Option<u64>) -> u64 {
    settings
        .others()
        .map(|c| known(c).unwrap_or(MAX_LEASE_MS))
        .fold(settings.lease_ms, u64::max)
        .min(MAX_LEASE_MS)
}

/// The role of this node in the election.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoleKind {
    /// Not a candidate.
    Observer,
    /// A candidate that is not standing.
    Follower,
    /// Standing in a round.
    Candidate,
    /// The controller.
    Controller,
}

/// A summary for the status, the API and the metrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// The role now.
    pub role: RoleKind,
    /// The recorded (granted) term.
    pub voted_term: u64,
    /// The candidate that term was granted to.
    pub voted_for: Option<String>,
    /// The controller this node knows of first hand: itself, or the holder of a lease it
    /// granted and that was renewed. With its term and the local time its lease ends.
    pub controller: Option<(String, u64, u64)>,
    /// Since when (local ms) this node is controller.
    pub controller_since: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Lease {
    holder: String,
    term: u64,
    until: u64,
    /// Renewed at least once: the holder won its term.
    confirmed: bool,
}

/// The quarantine of a node that started without a usable term record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Quarantine {
    start: u64,
    until: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Role {
    Follower,
    Candidate {
        term: u64,
        round: u64,
        started: u64,
        granted: BTreeSet<String>,
        refused: BTreeSet<String>,
    },
    Controller {
        term: u64,
        round: u64,
        round_started: u64,
        acks: BTreeSet<String>,
        refused: BTreeSet<String>,
        valid_until: u64,
        next_round: u64,
        since: u64,
    },
}

/// The election state of one node.
#[derive(Debug, Clone)]
pub struct Election {
    settings: Settings,
    record: TermRecord,
    /// The record last written (or read at the start).
    durable: TermRecord,
    quarantine: Option<Quarantine>,
    lease: Option<Lease>,
    role: Role,
    seen_term: u64,
    next_round: u64,
    next_attempt: Option<u64>,
    rng: u64,
    /// Stand whenever the rules allow, without back-off or hints (model tests: safety must
    /// not depend on either).
    eager: bool,
}

impl Election {
    /// The state after a (re)start at local time `now` with the persisted `record`; `seed`
    /// feeds the back-off. A record that names no candidate (a missing file, a fresh node, or
    /// one repaired by hand) starts the quarantine, at first for the longest lease of all
    /// ([`MAX_LEASE_MS`]); [`Self::narrow_quarantine`] shortens it.
    #[must_use]
    pub fn new(settings: Settings, record: TermRecord, now: u64, seed: u64) -> Self {
        let lease = match &record.granted_to {
            // The lease of the last grant to another candidate may still run.
            Some(holder) if *holder != settings.id => Some(Lease {
                holder: holder.clone(),
                term: record.term,
                until: now.saturating_add(permille(
                    record.lease_ms.max(settings.lease_ms),
                    RESTART_PERMILLE,
                )),
                confirmed: false,
            }),
            _ => None,
        };
        let quarantine = record.granted_to.is_none().then(|| Quarantine {
            start: now,
            until: now.saturating_add(permille(MAX_LEASE_MS, RESTART_PERMILLE)),
        });
        Self {
            seen_term: record.term,
            settings,
            durable: record.clone(),
            record,
            quarantine,
            lease,
            role: Role::Follower,
            next_round: 1,
            next_attempt: None,
            rng: seed | 1,
            eager: false,
        }
    }

    /// The settings in effect.
    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// The recorded term.
    #[must_use]
    pub fn record(&self) -> &TermRecord {
        &self.record
    }

    /// The highest term seen in any message.
    #[must_use]
    pub fn seen_term(&self) -> u64 {
        self.seen_term
    }

    /// Records a term known from elsewhere (the term fence of the driver), so this node never
    /// stands for a term at or below one a controller already held.
    pub fn observe_term(&mut self, term: u64) {
        self.seen_term = self.seen_term.max(term);
    }

    /// `record` was written durably: grants of it may be answered.
    pub fn persisted(&mut self, record: &TermRecord) {
        self.durable = record.clone();
    }

    /// Shortens the quarantine to `RESTART_PERMILLE` of `bound_ms` (see
    /// [`quarantine_bound`]) from its start; it never grows.
    pub fn narrow_quarantine(&mut self, bound_ms: u64) {
        let bound = bound_ms.clamp(self.settings.lease_ms, MAX_LEASE_MS);
        if let Some(q) = self.quarantine.as_mut() {
            q.until = q
                .until
                .min(q.start.saturating_add(permille(bound, RESTART_PERMILLE)));
        }
    }

    /// The local time the quarantine ends, while it forbids voting at `now`: it runs and
    /// there is another candidate who may hold a lease of this node (a single candidate grants
    /// only itself, and a node that is no candidate grants nothing).
    #[must_use]
    pub fn quarantine_until(&self, now: u64) -> Option<u64> {
        let others = self.settings.is_candidate() && self.settings.others().next().is_some();
        self.quarantine
            .filter(|q| others && now < q.until)
            .map(|q| q.until)
    }

    fn quarantined(&self, now: u64) -> bool {
        self.quarantine_until(now).is_some()
    }

    /// Ends the quarantine at once (unit tests of the other rules).
    #[cfg(test)]
    pub(crate) fn end_quarantine(&mut self) {
        self.quarantine = None;
    }

    /// Makes this node stand whenever the voting rules allow it, ignoring hints and
    /// back-off (for model tests).
    #[cfg(test)]
    pub(crate) fn set_eager(&mut self, eager: bool) {
        self.eager = eager;
    }

    fn random(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn random_between(&mut self, low: u64, high: u64) -> u64 {
        if high <= low {
            return low;
        }
        low + self.random() % (high - low + 1)
    }

    fn active_lease(&self, now: u64) -> Option<&Lease> {
        self.lease.as_ref().filter(|l| now < l.until)
    }

    /// Whether this node is controller at local time `now`, with its term and the local
    /// time its validity ends.
    #[must_use]
    pub fn controller_until(&self, now: u64) -> Option<(u64, u64)> {
        match &self.role {
            Role::Controller {
                term, valid_until, ..
            } if now < *valid_until => Some((*term, *valid_until)),
            _ => None,
        }
    }

    /// The summary at local time `now`.
    #[must_use]
    pub fn snapshot(&self, now: u64) -> Snapshot {
        let role = if !self.settings.is_candidate() {
            RoleKind::Observer
        } else {
            match self.role {
                Role::Follower => RoleKind::Follower,
                Role::Candidate { .. } => RoleKind::Candidate,
                Role::Controller { valid_until, .. } if now < valid_until => RoleKind::Controller,
                Role::Controller { .. } => RoleKind::Follower,
            }
        };
        let controller = match (&self.role, self.controller_until(now)) {
            (_, Some((term, until))) => Some((self.settings.id.clone(), term, until)),
            _ => self
                .active_lease(now)
                .filter(|l| l.confirmed && l.holder != self.settings.id)
                .map(|l| (l.holder.clone(), l.term, l.until)),
        };
        let controller_since = match (&self.role, role) {
            (Role::Controller { since, .. }, RoleKind::Controller) => Some(*since),
            _ => None,
        };
        Snapshot {
            role,
            voted_term: self.record.term,
            voted_for: self.record.granted_to.clone(),
            controller,
            controller_since,
        }
    }

    /// Applies new settings (a config change). A change of the candidates or of this node's
    /// id ends a candidacy or a term: the majority was counted against the old list. So does
    /// another `lease_ms`: a round asked the voters for leases of the old length while the
    /// holder would count its validity with the new one (too long when it grew), and the node
    /// publishes the new length as the bound of what it relies on (too short when it shrank).
    pub fn reconfigure(&mut self, now: u64, settings: Settings) -> Vec<Effect> {
        if settings == self.settings {
            return Vec::new();
        }
        let mut effects = Vec::new();
        let ends_term = settings.candidates != self.settings.candidates
            || settings.id != self.settings.id
            || settings.lease_ms != self.settings.lease_ms;
        if ends_term {
            self.give_up(now, &mut effects, false);
            self.next_attempt = None;
        }
        self.settings = settings;
        effects
    }

    // ---- voter side ----------------------------------------------------------------

    /// Answers an ask at local time `now`. When the answer is a grant whose record is not
    /// yet durable, the record is returned too and must be persisted before the answer is
    /// sent; if that fails, the driver restores the machine as it was before this call and
    /// answers [`Refusal::Storage`] instead. After a successful write it calls
    /// [`Self::persisted`].
    pub fn on_ask(&mut self, now: u64, ask: &Ask) -> (Answer, Option<TermRecord>) {
        self.seen_term = self.seen_term.max(ask.term);
        let refuse = |this: &Self, reason| {
            let holder = this.active_lease(now).map(|l| l.holder.clone());
            (
                Answer::refused(this.record.term, ask.round, reason, holder),
                None,
            )
        };
        if !self.settings.is_candidate()
            || !self.settings.candidates.contains(&ask.candidate)
            || ask.candidate == self.settings.id
        {
            return refuse(self, Refusal::NotCandidate);
        }
        if ask.candidates != self.settings.candidates {
            return refuse(self, Refusal::CandidatesDiffer);
        }
        if ask.lease_ms > MAX_LEASE_MS {
            return refuse(self, Refusal::InvalidLease);
        }
        if self.quarantined(now) {
            return refuse(self, Refusal::Quarantine);
        }
        if ask.term < self.record.term {
            return refuse(self, Refusal::StaleTerm);
        }
        let same_term = ask.term == self.record.term;
        if same_term && self.record.granted_to.as_deref() != Some(ask.candidate.as_str()) {
            return refuse(self, Refusal::TermTaken);
        }
        if !same_term
            && self
                .active_lease(now)
                .is_some_and(|l| l.holder != ask.candidate)
        {
            return refuse(self, Refusal::Leased);
        }
        // Granted.
        let lease_ms = self.settings.lease_ms.max(ask.lease_ms);
        let mut effects = Vec::new();
        if !matches!(self.role, Role::Follower) {
            // Cannot happen while this node holds its own lease; kept as a guard.
            self.give_up(now, &mut effects, false);
        }
        if same_term {
            self.record.lease_ms = self.record.lease_ms.max(lease_ms);
        } else {
            self.record = TermRecord {
                term: ask.term,
                granted_to: Some(ask.candidate.clone()),
                lease_ms,
            };
        }
        // Whatever is not on disk yet must be before the answer leaves, also a record an
        // earlier failed write left behind.
        let persist = (self.record != self.durable).then(|| self.record.clone());
        let until = now.saturating_add(lease_ms);
        let keep = self
            .lease
            .as_ref()
            .filter(|l| l.holder == ask.candidate && l.term == ask.term);
        let confirmed = ask.kind == AskKind::Renew || keep.is_some_and(|l| l.confirmed);
        let until = keep.map_or(until, |l| l.until.max(until));
        self.lease = Some(Lease {
            holder: ask.candidate.clone(),
            term: ask.term,
            until,
            confirmed,
        });
        (Answer::granted(ask.term, ask.round), persist)
    }

    /// A candidate gives back a term: its lease ends now if it is the one this node holds.
    pub fn on_release(&mut self, release: &Release) {
        if self.lease.as_ref().is_some_and(|l| {
            l.holder == release.candidate
                && l.term == release.term
                && self.record.term == release.term
        }) {
            self.lease = None;
        }
    }

    // ---- candidate side ------------------------------------------------------------

    /// The timer: renews, steps down, gives up a round, or stands, at local time `now`.
    pub fn tick(&mut self, now: u64, hints: Hints) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.quarantine.is_some_and(|q| now >= q.until) {
            self.quarantine = None;
        }
        match self.role {
            Role::Controller {
                valid_until,
                next_round,
                ..
            } => {
                if now >= valid_until {
                    self.give_up(now, &mut effects, true);
                } else if now >= next_round {
                    self.start_renewal(now, &mut effects);
                }
            }
            Role::Candidate { started, .. } => {
                if now >= started.saturating_add(renew_interval(self.settings.lease_ms)) {
                    self.give_up(now, &mut effects, true);
                }
            }
            Role::Follower => self.maybe_stand(now, hints, &mut effects),
        }
        effects
    }

    fn maybe_stand(&mut self, now: u64, hints: Hints, effects: &mut Vec<Effect>) {
        if !self.settings.is_candidate() {
            self.next_attempt = None;
            return;
        }
        if self.quarantined(now) {
            // Standing grants this node a term it may have granted another candidate before.
            self.next_attempt = None;
            return;
        }
        let single = self.settings.candidates.len() == 1;
        let free = self
            .active_lease(now)
            .is_none_or(|l| l.holder == self.settings.id);
        let allowed =
            free && (single || self.eager || (hints.majority_reachable && !hints.controller_seen));
        if !allowed {
            self.next_attempt = None;
            return;
        }
        match self.next_attempt {
            _ if single || self.eager => self.stand(now, effects),
            None => {
                let wait = self.random_between(0, self.settings.lease_ms / 4);
                self.next_attempt = Some(now.saturating_add(wait));
                if wait == 0 {
                    self.stand(now, effects);
                }
            }
            Some(at) if now >= at => self.stand(now, effects),
            Some(_) => {}
        }
    }

    fn take_round(&mut self) -> u64 {
        let r = self.next_round;
        self.next_round += 1;
        r
    }

    fn ask(&self, kind: AskKind, term: u64, round: u64) -> Ask {
        Ask {
            kind,
            candidate: self.settings.id.clone(),
            term,
            round,
            lease_ms: self.settings.lease_ms,
            candidates: self.settings.candidates.clone(),
        }
    }

    fn stand(&mut self, now: u64, effects: &mut Vec<Effect>) {
        self.next_attempt = None;
        let term = self.record.term.max(self.seen_term) + 1;
        let round = self.take_round();
        let lease_ms = self.settings.lease_ms;
        self.record = TermRecord {
            term,
            granted_to: Some(self.settings.id.clone()),
            lease_ms,
        };
        self.seen_term = term;
        self.lease = Some(Lease {
            holder: self.settings.id.clone(),
            term,
            until: now.saturating_add(lease_ms),
            confirmed: false,
        });
        effects.push(Effect::Persist(self.record.clone()));
        let ask = self.ask(AskKind::Request, term, round);
        for to in self.settings.others() {
            effects.push(Effect::Ask {
                to: to.clone(),
                ask: ask.clone(),
            });
        }
        let mut granted = BTreeSet::new();
        granted.insert(self.settings.id.clone());
        self.role = Role::Candidate {
            term,
            round,
            started: now,
            granted,
            refused: BTreeSet::new(),
        };
        self.check_won(now);
    }

    fn start_renewal(&mut self, now: u64, effects: &mut Vec<Effect>) {
        let round = self.take_round();
        let lease_ms = self.settings.lease_ms;
        let interval = renew_interval(lease_ms);
        let id = self.settings.id.clone();
        let Role::Controller {
            term,
            round: r,
            round_started,
            acks,
            refused,
            valid_until,
            next_round,
            ..
        } = &mut self.role
        else {
            return;
        };
        let term = *term;
        *r = round;
        *round_started = now;
        *next_round = now.saturating_add(interval);
        acks.clear();
        acks.insert(id.clone());
        refused.clear();
        // The controller renews its own lease as a voter.
        self.lease = Some(Lease {
            holder: id,
            term,
            until: now.saturating_add(lease_ms),
            confirmed: true,
        });
        if self.settings.majority() <= 1 {
            *valid_until =
                (*valid_until).max(now.saturating_add(permille(lease_ms, HOLDER_PERMILLE)));
        }
        let ask = self.ask(AskKind::Renew, term, round);
        for to in self.settings.others() {
            effects.push(Effect::Ask {
                to: to.clone(),
                ask: ask.clone(),
            });
        }
    }

    fn check_won(&mut self, now: u64) {
        let majority = self.settings.majority();
        let holder_ms = permille(self.settings.lease_ms, HOLDER_PERMILLE);
        let interval = renew_interval(self.settings.lease_ms);
        if let Role::Candidate {
            term,
            round,
            started,
            granted,
            ..
        } = &self.role
            && granted.len() >= majority
        {
            let valid_until = started.saturating_add(holder_ms);
            if now < valid_until {
                self.role = Role::Controller {
                    term: *term,
                    round: *round,
                    round_started: *started,
                    acks: granted.clone(),
                    refused: BTreeSet::new(),
                    valid_until,
                    next_round: started.saturating_add(interval),
                    since: now,
                };
            }
        }
    }

    /// An answer of voter `from` arrived at local time `now`.
    pub fn on_answer(&mut self, now: u64, from: &str, answer: &Answer) -> Vec<Effect> {
        self.seen_term = self.seen_term.max(answer.term);
        let mut effects = Vec::new();
        if !self.settings.others().any(|c| c == from) {
            return effects;
        }
        let majority = self.settings.majority();
        let n = self.settings.candidates.len();
        let holder_ms = permille(self.settings.lease_ms, HOLDER_PERMILLE);
        match &mut self.role {
            Role::Candidate {
                term,
                round,
                granted,
                refused,
                ..
            } if answer.round == *round => {
                if answer.granted && answer.term == *term {
                    refused.remove(from);
                    granted.insert(from.to_owned());
                    self.check_won(now);
                } else if !answer.granted && !granted.contains(from) {
                    refused.insert(from.to_owned());
                    // Another candidate stands or holds the term, or ours is behind: give the
                    // round up at once, so its grants are free again for whoever is ahead.
                    let contended = matches!(
                        answer.reason,
                        Some(Refusal::Leased | Refusal::TermTaken | Refusal::StaleTerm)
                    );
                    if contended || refused.len() > n - majority {
                        self.give_up(now, &mut effects, true);
                    }
                }
            }
            Role::Controller {
                term,
                round,
                round_started,
                acks,
                refused,
                valid_until,
                ..
            } if answer.round == *round => {
                if answer.granted && answer.term == *term {
                    refused.remove(from);
                    acks.insert(from.to_owned());
                    if acks.len() >= majority && now < *valid_until {
                        *valid_until = (*valid_until).max(round_started.saturating_add(holder_ms));
                    }
                } else if !answer.granted && !acks.contains(from) {
                    refused.insert(from.to_owned());
                    if refused.len() > n - majority {
                        // This round cannot reach a majority: the others moved on.
                        self.give_up(now, &mut effects, true);
                    }
                }
            }
            _ => {}
        }
        effects
    }

    /// The persisting of the last [`Effect::Persist`] failed: the round it belonged to never
    /// started.
    pub fn abort(&mut self, now: u64) {
        let mut ignored = Vec::new();
        self.give_up(now, &mut ignored, false);
        self.next_attempt = Some(now.saturating_add(self.backoff_after_failure()));
    }

    fn backoff_after_failure(&mut self) -> u64 {
        let lease = self.settings.lease_ms;
        self.random_between(lease / 8, lease / 2)
    }

    /// Ends a candidacy or a term: back to follower, the own lease and (with `release`) the
    /// grants of the others are given back.
    fn give_up(&mut self, now: u64, effects: &mut Vec<Effect>, release: bool) {
        let term = match self.role {
            Role::Follower => return,
            Role::Candidate { term, .. } | Role::Controller { term, .. } => term,
        };
        self.role = Role::Follower;
        if self
            .lease
            .as_ref()
            .is_some_and(|l| l.holder == self.settings.id && l.term == term)
        {
            self.lease = None;
        }
        if release {
            for to in self.settings.others() {
                effects.push(Effect::Release {
                    to: to.clone(),
                    release: Release {
                        candidate: self.settings.id.clone(),
                        term,
                    },
                });
            }
            let wait = self.backoff_after_failure();
            self.next_attempt = Some(now.saturating_add(wait));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const L: u64 = 3000;

    fn settings(id: &str, n: usize) -> Settings {
        Settings::new(id, (0..n).map(|i| format!("n{i}")), L)
    }

    fn node(id: &str, n: usize) -> Election {
        let mut e = Election::new(settings(id, n), TermRecord::default(), 0, 7);
        e.end_quarantine();
        e
    }

    fn ask(c: &str, term: u64) -> Ask {
        Ask {
            kind: AskKind::Request,
            candidate: c.into(),
            term,
            round: 1,
            lease_ms: L,
            candidates: vec!["n0".into(), "n1".into(), "n2".into()],
        }
    }

    const GO: Hints = Hints {
        majority_reachable: true,
        controller_seen: false,
    };

    fn asks(effects: &[Effect]) -> Vec<(String, Ask)> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Ask { to, ask } => Some((to.clone(), ask.clone())),
                _ => None,
            })
            .collect()
    }

    /// Ticks `e` until it stands; returns the time and the effects.
    fn stand(e: &mut Election, mut now: u64) -> (u64, Vec<Effect>) {
        loop {
            let fx = e.tick(now, GO);
            if !fx.is_empty() {
                return (now, fx);
            }
            now += 10;
            assert!(now < 100_000, "never stood");
        }
    }

    #[test]
    fn a_single_candidate_is_controller_at_once_and_stays() {
        let mut e = node("n0", 1);
        let fx = e.tick(
            0,
            Hints {
                majority_reachable: false,
                controller_seen: false,
            },
        );
        assert_eq!(
            fx,
            vec![Effect::Persist(TermRecord {
                term: 1,
                granted_to: Some("n0".into()),
                lease_ms: L
            })]
        );
        for t in (0..60_000).step_by(100) {
            assert!(asks(&e.tick(t, GO)).is_empty());
            assert!(e.controller_until(t).is_some(), "not controller at {t}");
        }
        assert_eq!(e.snapshot(60_000).role, RoleKind::Controller);
    }

    #[test]
    fn three_candidates_elect_one_and_renew() {
        let mut a = node("n0", 3);
        let mut b = node("n1", 3);
        let mut c = node("n2", 3);
        let (t0, fx) = stand(&mut a, 0);
        assert!(matches!(fx[0], Effect::Persist(_)), "{fx:?}");
        let sent = asks(&fx);
        assert_eq!(sent.len(), 2);
        let (ans_b, p) = b.on_ask(t0 + 5, &sent[0].1);
        assert!(ans_b.granted);
        b.persisted(&p.unwrap());
        let (ans_c, _) = c.on_ask(t0 + 5, &sent[1].1);
        assert!(ans_c.granted);
        assert!(a.on_answer(t0 + 10, "n1", &ans_b).is_empty());
        let (term, until) = a.controller_until(t0 + 10).unwrap();
        assert_eq!(term, 1);
        assert_eq!(until, t0 + 2700);
        // b and c refuse to grant anyone else while the lease runs, and do not stand.
        assert!(b.tick(t0 + 500, GO).is_empty());
        let mut d_ask = sent[0].1.clone();
        d_ask.candidate = "n2".into();
        d_ask.term = 2;
        let (refused, _) = b.on_ask(t0 + 600, &d_ask);
        assert_eq!(refused.reason, Some(Refusal::Leased));
        assert_eq!(refused.holder.as_deref(), Some("n0"));
        // Renewal after a third of a lease.
        let fx = a.tick(t0 + 1000, GO);
        let renew = asks(&fx);
        assert_eq!(renew.len(), 2);
        assert_eq!(renew[0].1.kind, AskKind::Renew);
        let (ok, p) = b.on_ask(t0 + 1005, &renew[0].1);
        assert!(ok.granted && p.is_none());
        a.on_answer(t0 + 1010, "n1", &ok);
        assert_eq!(a.controller_until(t0 + 1010).unwrap().1, t0 + 1000 + 2700);
        // b now knows the controller first hand.
        assert_eq!(
            b.snapshot(t0 + 1010).controller.map(|c| c.0),
            Some("n0".to_owned())
        );
    }

    #[test]
    fn the_controller_steps_down_when_it_cannot_renew() {
        let mut a = node("n0", 3);
        let mut b = node("n1", 3);
        let (t0, fx) = stand(&mut a, 0);
        let sent = asks(&fx);
        let (ans, _) = b.on_ask(t0 + 1, &sent[0].1);
        a.on_answer(t0 + 2, "n1", &ans);
        assert!(a.controller_until(t0 + 2).is_some());
        // No answers any more.
        let mut released = false;
        for t in (t0..t0 + 5000).step_by(50) {
            for e in a.tick(t, GO) {
                released |= matches!(e, Effect::Release { .. });
            }
            if t >= t0 + 2700 {
                assert!(a.controller_until(t).is_none(), "still controller at {t}");
            }
        }
        assert!(released);
    }

    #[test]
    fn a_split_vote_is_given_up_and_released() {
        let mut a = node("n0", 3);
        let mut b = node("n1", 3);
        let (t0, fa) = stand(&mut a, 0);
        let (t1, fb) = stand(&mut b, t0);
        // b refuses a (it holds its own lease) and a refuses b.
        let (ra, _) = b.on_ask(t1 + 1, &asks(&fa)[0].1);
        assert!(!ra.granted, "{ra:?}");
        let (rb, _) = a.on_ask(t1 + 1, &asks(&fb)[0].1);
        assert!(!rb.granted);
        // A refusal for another candidate ends the round at once, and the grants are
        // released.
        let fx = a.on_answer(t1 + 2, "n1", &ra);
        assert!(
            fx.iter().any(|e| matches!(e, Effect::Release { .. })),
            "{fx:?}"
        );
        assert!(a.controller_until(t1 + 2).is_none());
        assert_eq!(a.snapshot(t1 + 2).role, RoleKind::Follower);
        // a's own lease is free again: it grants b's next term.
        let mut ask = asks(&fb)[0].1.clone();
        ask.term = 5;
        let (g, _) = a.on_ask(t1 + 3, &ask);
        assert!(g.granted, "{g:?}");
    }

    #[test]
    fn a_round_without_answers_ends_after_the_renew_interval() {
        let mut a = node("n0", 5);
        let (t0, _) = stand(&mut a, 0);
        assert!(a.tick(t0 + 999, GO).is_empty());
        let fx = a.tick(t0 + 1000, GO);
        assert_eq!(
            fx.iter()
                .filter(|e| matches!(e, Effect::Release { .. }))
                .count(),
            4
        );
        assert_eq!(a.snapshot(t0 + 1000).role, RoleKind::Follower);
    }

    #[test]
    fn one_grant_per_term_and_no_lower_terms() {
        let mut v = node("n0", 3);
        let ask = |c: &str, term| Ask {
            kind: AskKind::Request,
            candidate: c.into(),
            term,
            round: 1,
            lease_ms: L,
            candidates: vec!["n0".into(), "n1".into(), "n2".into()],
        };
        let (g, p) = v.on_ask(0, &ask("n1", 4));
        assert!(g.granted);
        v.persisted(&p.unwrap());
        // A duplicate is granted again (idempotent), without a new record.
        let (dup, p) = v.on_ask(1, &ask("n1", 4));
        assert!(dup.granted && p.is_none());
        // The same term for another candidate: never, even after the lease.
        assert_eq!(
            v.on_ask(10_000, &ask("n2", 4)).0.reason,
            Some(Refusal::TermTaken)
        );
        assert_eq!(
            v.on_ask(10_000, &ask("n2", 3)).0.reason,
            Some(Refusal::StaleTerm)
        );
        assert!(v.on_ask(10_000, &ask("n2", 5)).0.granted);
        // Another candidate list or a stranger is refused.
        let mut other = ask("n1", 9);
        other.candidates.pop();
        assert_eq!(
            v.on_ask(20_000, &other).0.reason,
            Some(Refusal::CandidatesDiffer)
        );
        assert_eq!(
            v.on_ask(20_000, &ask("zz", 9)).0.reason,
            Some(Refusal::NotCandidate)
        );
    }

    #[test]
    fn a_restarted_voter_keeps_its_term_and_assumes_its_lease() {
        let mut v = node("n0", 3);
        let ask = |c: &str, term| Ask {
            kind: AskKind::Request,
            candidate: c.into(),
            term,
            round: 1,
            lease_ms: L,
            candidates: vec!["n0".into(), "n1".into(), "n2".into()],
        };
        let (_, record) = v.on_ask(0, &ask("n1", 4));
        let record = record.unwrap();
        // Restart at a much later local time, from the persisted record only.
        let mut v = Election::new(settings("n0", 3), record, 50_000, 1);
        assert_eq!(
            v.on_ask(50_001, &ask("n2", 4)).0.reason,
            Some(Refusal::TermTaken)
        );
        assert_eq!(
            v.on_ask(50_001, &ask("n2", 5)).0.reason,
            Some(Refusal::Leased)
        );
        // The holder itself may renew at once.
        let mut renew = ask("n1", 4);
        renew.kind = AskKind::Renew;
        assert!(v.on_ask(50_002, &renew).0.granted);
        // A lease that is not renewed ends; then another candidate may have a newer term.
        assert!(v.on_ask(50_002 + 3301, &ask("n2", 5)).0.granted);
    }

    #[test]
    fn a_release_frees_only_the_released_term() {
        let mut v = node("n0", 3);
        let ask = |c: &str, term| Ask {
            kind: AskKind::Request,
            candidate: c.into(),
            term,
            round: 1,
            lease_ms: L,
            candidates: vec!["n0".into(), "n1".into(), "n2".into()],
        };
        v.on_ask(0, &ask("n1", 4));
        // A stale release of an older term changes nothing.
        v.on_release(&Release {
            candidate: "n1".into(),
            term: 3,
        });
        assert!(!v.on_ask(1, &ask("n2", 5)).0.granted);
        // Someone else cannot release n1's lease (the sender is verified by the driver).
        v.on_release(&Release {
            candidate: "n2".into(),
            term: 4,
        });
        assert!(!v.on_ask(2, &ask("n2", 5)).0.granted);
        v.on_release(&Release {
            candidate: "n1".into(),
            term: 4,
        });
        assert!(v.on_ask(3, &ask("n2", 5)).0.granted);
    }

    #[test]
    fn a_longer_lease_of_the_asker_is_honoured() {
        let mut v = node("n0", 3);
        let mut ask = Ask {
            kind: AskKind::Request,
            candidate: "n1".into(),
            term: 1,
            round: 1,
            lease_ms: 10_000,
            candidates: vec!["n0".into(), "n1".into(), "n2".into()],
        };
        let (_, rec) = v.on_ask(0, &ask);
        assert_eq!(rec.unwrap().lease_ms, 10_000);
        ask.candidate = "n2".into();
        ask.term = 2;
        assert!(!v.on_ask(9_999, &ask).0.granted);
        assert!(v.on_ask(10_000, &ask).0.granted);
    }

    #[test]
    fn candidates_wait_for_hints_but_a_single_one_does_not() {
        let mut a = node("n0", 3);
        let quiet = Hints {
            majority_reachable: false,
            controller_seen: false,
        };
        for t in (0..20_000).step_by(10) {
            assert!(a.tick(t, quiet).is_empty());
        }
        let seen = Hints {
            majority_reachable: true,
            controller_seen: true,
        };
        for t in (20_000..40_000).step_by(10) {
            assert!(a.tick(t, seen).is_empty());
        }
        let mut o = Election::new(
            Settings::new("x", ["n0".to_owned(), "n1".to_owned(), "n2".to_owned()], L),
            TermRecord::default(),
            0,
            3,
        );
        for t in (0..20_000).step_by(10) {
            assert!(o.tick(t, GO).is_empty());
        }
        assert_eq!(o.snapshot(0).role, RoleKind::Observer);
    }

    #[test]
    fn a_new_candidate_list_ends_the_term() {
        let mut a = node("n0", 1);
        a.tick(0, GO);
        assert!(a.controller_until(1).is_some());
        let fx = a.reconfigure(2, settings("n0", 3));
        assert!(fx.is_empty());
        assert!(a.controller_until(3).is_none());
    }

    #[test]
    fn another_lease_length_ends_the_term() {
        // Three candidates: a round asked for leases of L; counting it with 2 L afterwards
        // would outlast the voters' leases.
        let mut a = node("n0", 3);
        let mut b = node("n1", 3);
        let (t0, fx) = stand(&mut a, 0);
        let (ans, _) = b.on_ask(t0 + 1, &asks(&fx)[0].1);
        let longer = Settings::new("n0", (0..3).map(|i| format!("n{i}")), 2 * L);
        a.reconfigure(t0 + 1, longer);
        a.on_answer(t0 + 2, "n1", &ans);
        assert!(
            a.controller_until(t0 + 2).is_none(),
            "won with the old round"
        );
        // A single candidate stands again at once, with the new length.
        let mut one = node("n0", 1);
        one.tick(0, GO);
        one.reconfigure(1, Settings::new("n0", ["n0".to_owned()], 2 * L));
        assert!(one.controller_until(1).is_none());
        one.tick(2, GO);
        assert_eq!(
            one.controller_until(2),
            Some((2, 2 + permille(2 * L, HOLDER_PERMILLE)))
        );
        one.reconfigure(3, settings("n0", 1));
        assert!(one.controller_until(4).is_none());
    }

    /// The voter's side of a failed write: the driver restores the machine it copied before
    /// the ask (`controller.rs` and the simulation do exactly this).
    fn ask_with_failing_disk(v: &mut Election, now: u64, a: &Ask) -> Answer {
        let before = v.clone();
        let (answer, persist) = v.on_ask(now, a);
        if persist.is_some() {
            *v = before;
            return Answer::refused(v.record().term, a.round, Refusal::Storage, None);
        }
        answer
    }

    fn ask_with_disk(v: &mut Election, disk: &mut TermRecord, now: u64, a: &Ask) -> Answer {
        let (answer, persist) = v.on_ask(now, a);
        if let Some(r) = persist {
            *disk = r.clone();
            v.persisted(&r);
        }
        answer
    }

    #[test]
    fn a_grant_that_could_not_be_written_leaves_nothing_behind() {
        // The scenario of the review: v stood for term 1 (on disk); its disk fills up, so it
        // answers A's ask for term 2 with `storage`. Before the fix it kept (2, A) and A's
        // lease in memory, granted A's renewals from memory only, and after a restart within
        // the lease (disk still (1, v)) granted w term 3 while A was controller.
        let mut v = node("n0", 3);
        let mut disk = TermRecord {
            term: 1,
            granted_to: Some("n0".into()),
            lease_ms: L,
        };
        v.persisted(&disk);
        v.record = disk.clone();
        let refused = ask_with_failing_disk(&mut v, 10, &ask("n1", 2));
        assert_eq!(refused.reason, Some(Refusal::Storage));
        assert_eq!(v.record(), &disk, "the grant stayed in memory");
        assert!(v.active_lease(11).is_none(), "the lease stayed in memory");
        // A's renewal of term 2 is no longer granted from memory: it needs the disk again.
        let mut renew = ask("n1", 2);
        renew.kind = AskKind::Renew;
        let (_, persist) = v.clone().on_ask(20, &renew);
        assert!(
            persist.is_some(),
            "a renewal granted without a durable record"
        );
        assert_eq!(
            ask_with_failing_disk(&mut v, 20, &renew).reason,
            Some(Refusal::Storage)
        );
        // Once the disk works, the grant is written before it is answered, and a restart
        // from that disk keeps the lease for A.
        assert!(ask_with_disk(&mut v, &mut disk, 30, &renew).granted);
        assert_eq!(disk.granted_to.as_deref(), Some("n1"));
        assert_eq!(disk.term, 2);
        let mut v = Election::new(settings("n0", 3), disk, 40, 1);
        assert_eq!(v.on_ask(41, &ask("n2", 3)).0.reason, Some(Refusal::Leased));
    }

    #[test]
    fn a_longer_lease_that_could_not_be_written_is_not_kept() {
        let mut v = node("n0", 3);
        let mut disk = TermRecord::default();
        assert!(ask_with_disk(&mut v, &mut disk, 0, &ask("n1", 1)).granted);
        assert_eq!(disk.lease_ms, L);
        // The same term with a longer lease must be written; it fails, and nothing changes.
        let mut long = ask("n1", 1);
        long.kind = AskKind::Renew;
        long.lease_ms = 4 * L;
        assert_eq!(
            ask_with_failing_disk(&mut v, 10, &long).reason,
            Some(Refusal::Storage)
        );
        assert_eq!(v.record().lease_ms, L);
        // A record left behind by an earlier failure (here: put into memory by hand) is
        // written with the next grant even when that grant changes nothing itself.
        v.record.lease_ms = 4 * L;
        let (answer, persist) = v.on_ask(20, &ask("n1", 1));
        assert!(answer.granted);
        assert_eq!(persist.map(|r| r.lease_ms), Some(4 * L));
        // A successful write of the longer lease survives a restart.
        let mut v = node("n0", 3);
        let mut disk = TermRecord::default();
        ask_with_disk(&mut v, &mut disk, 0, &ask("n1", 1));
        assert!(ask_with_disk(&mut v, &mut disk, 10, &long).granted);
        assert_eq!(disk.lease_ms, 4 * L);
        let mut v = Election::new(settings("n0", 3), disk, 0, 1);
        let late = permille(4 * L, RESTART_PERMILLE);
        assert_eq!(
            v.on_ask(late - 1, &ask("n2", 2)).0.reason,
            Some(Refusal::Leased)
        );
        assert!(v.on_ask(late, &ask("n2", 2)).0.granted);
    }

    #[test]
    fn a_failed_write_of_a_candidacy_keeps_the_node_from_standing_on_it() {
        let mut a = node("n0", 3);
        let (t0, fx) = stand(&mut a, 0);
        let Effect::Persist(record) = &fx[0] else {
            panic!("{fx:?}")
        };
        assert_eq!(record.granted_to.as_deref(), Some("n0"));
        a.abort(t0);
        assert_eq!(a.snapshot(t0).role, RoleKind::Follower);
        // The record of the aborted round is not durable: the next grant writes its own.
        let (g, persist) = a.on_ask(t0 + 1, &ask("n1", record.term + 1));
        assert!(g.granted);
        assert!(persist.is_some());
    }

    #[test]
    fn asks_with_an_overlong_lease_are_refused() {
        let mut v = node("n0", 3);
        let mut a = ask("n1", 1);
        a.lease_ms = MAX_LEASE_MS + 1;
        assert_eq!(v.on_ask(0, &a).0.reason, Some(Refusal::InvalidLease));
        a.lease_ms = MAX_LEASE_MS;
        assert!(v.on_ask(0, &a).0.granted);
        assert_eq!(
            Settings::new("n0", ["n0".to_owned()], u64::MAX).lease_ms,
            MAX_LEASE_MS
        );
        assert_eq!(MAX_LEASE_MS, u64::from(gammity_config::model::MAX_LEASE_MS));
        for r in Refusal::ALL {
            assert_eq!(Refusal::parse(r.as_str()), Some(r));
        }
    }

    #[test]
    fn a_node_without_a_record_neither_grants_nor_stands_during_its_quarantine() {
        // Before the fix a wiped data_dir read as term 0 without a lease: the node granted at
        // once, even while the holder of its forgotten grant was still controller.
        let mut v = Election::new(settings("n0", 3), TermRecord::default(), 1000, 3);
        assert_eq!(
            v.quarantine_until(1000),
            Some(1000 + permille(MAX_LEASE_MS, RESTART_PERMILLE))
        );
        assert_eq!(
            v.on_ask(1001, &ask("n1", 9)).0.reason,
            Some(Refusal::Quarantine)
        );
        for t in (1000..10_000).step_by(10) {
            assert!(
                v.tick(t, GO).is_empty(),
                "stood during the quarantine at {t}"
            );
        }
        // The heartbeat names the lease of every other candidate: 1.1 x the longest.
        let known = |c: &str| match c {
            "n1" => Some(2 * L),
            "n2" => Some(L),
            _ => None,
        };
        let s = settings("n0", 3);
        assert_eq!(quarantine_bound(&s, known), 2 * L);
        assert_eq!(
            quarantine_bound(&s, |c| known(c).filter(|_| c != "n2")),
            MAX_LEASE_MS
        );
        v.narrow_quarantine(quarantine_bound(&s, known));
        let end = 1000 + permille(2 * L, RESTART_PERMILLE);
        assert_eq!(v.quarantine_until(1000), Some(end));
        // It never grows again.
        v.narrow_quarantine(MAX_LEASE_MS);
        assert_eq!(v.quarantine_until(1000), Some(end));
        assert_eq!(
            v.on_ask(end - 1, &ask("n1", 9)).0.reason,
            Some(Refusal::Quarantine)
        );
        assert!(v.on_ask(end, &ask("n1", 9)).0.granted);
        // A repaired file ({"term": T}) is treated the same; its term still counts.
        let repaired = TermRecord {
            term: 7,
            granted_to: None,
            lease_ms: 0,
        };
        let mut r = Election::new(settings("n0", 3), repaired, 0, 3);
        assert!(r.quarantine_until(0).is_some());
        r.narrow_quarantine(L);
        assert_eq!(
            r.on_ask(3299, &ask("n1", 8)).0.reason,
            Some(Refusal::Quarantine)
        );
        assert_eq!(
            r.on_ask(3300, &ask("n1", 6)).0.reason,
            Some(Refusal::StaleTerm)
        );
        assert!(r.on_ask(3300, &ask("n1", 8)).0.granted);
        // A single candidate grants only itself: no quarantine.
        let mut one = Election::new(settings("n0", 1), TermRecord::default(), 0, 3);
        assert!(!one.tick(0, GO).is_empty());
        assert!(one.controller_until(1).is_some());
    }

    #[test]
    fn hints_count_only_answering_nodes_and_valid_claims() {
        let s = settings("n0", 3);
        let hint = |id, answering, names| PeerHint {
            id,
            answering,
            names,
        };
        let h = Hints::from_peers(&s, [hint("n1", true, None), hint("n2", false, Some("n2"))]);
        assert_eq!(h, GO, "a silent node's claim counted");
        let h = Hints::from_peers(&s, [hint("n1", true, Some("n2"))]);
        assert!(h.majority_reachable && h.controller_seen, "second hand");
        let h = Hints::from_peers(&s, [hint("n1", true, Some("n0"))]);
        assert!(!h.controller_seen, "a stale claim of this node itself");
        let h = Hints::from_peers(&s, [hint("n1", false, None), hint("n2", false, None)]);
        assert!(!h.majority_reachable);
        // An answering observer is no candidate.
        let h = Hints::from_peers(&s, [hint("x", true, None)]);
        assert!(!h.majority_reachable);
    }

    #[test]
    fn observed_terms_raise_the_next_candidacy() {
        let mut a = node("n0", 3);
        a.observe_term(41);
        let (_, fx) = stand(&mut a, 0);
        assert_eq!(asks(&fx)[0].1.term, 42);
    }
}
