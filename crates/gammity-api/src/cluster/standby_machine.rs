//! The state machine of the hot-standby pair (task 15.12, AD-56) as a pure function of what
//! it observed and a clock it is given: no I/O, no timers, no randomness, so every rule can
//! be tested with a fake clock (and with randomised partitions in `standby_sim.rs`).
//!
//! A node is `init` (deciding), `active` (its push outputs send) or `passive` (they are
//! built and idle). The rules, on the heartbeat the two nodes exchange:
//!
//! - **Start**: wait `dead_after_ms` for the peer. Peer active: passive (a returning node
//!   stays passive, unless `preempt` and it ranks higher: then it asks for the role, see
//!   below). Peer passive: active. Peer deciding too: the higher rank becomes active, the
//!   other passive. No answer in time: active, but only while the witnesses are up (or none
//!   are configured); an isolated node becomes passive.
//! - **Rank**: higher `priority`, then the lower node id. Both nodes compute the same order.
//! - **Two actives** (a partition healed): the one that ranks lower becomes passive at once.
//! - **Peer lost** (no heartbeat for `dead_after_ms`): a passive node becomes active while
//!   the witnesses are up; an active node becomes passive when the witnesses are down (it is
//!   the isolated one). With no witnesses configured a node that cannot hear its peer is
//!   active.
//! - **Both passive** while they hear each other: the one that did not hand the role over by
//!   hand (`yielded`) becomes active; when neither did, the higher rank.
//! - **Preempt**: a returning node with `preempt` that outranks the active peer reports
//!   `wants_preempt` once it has run for `preempt_delay_ms` and its gated streams are on air
//!   ([`Machine::set_ready`]); the active peer hands over (becomes passive), and the
//!   returning node, seeing a passive peer that ranks lower, becomes active. There are never
//!   two actives.
//! - **Settling**: a node that stops being active reports `settled: false` for `settle_ms`
//!   (the time its session outputs need to end their sessions); a peer never takes the role
//!   from a passive node that has not settled, so a destination never sees two publishers.
//! - **Forced**: a promotion with `force` ([`Machine::force_promote`]) is not undone by the
//!   witnesses while the peer stays unheard; once the peer is heard the normal rules apply.
//! - **By hand** ([`Machine::demote`], [`Machine::promote`]): the switch demotes the active
//!   node first (it marks itself `yielded`, so it does not take the role back by rank) and
//!   then promotes the other. A yielded node forgets it once the peer is active or gone.
//!
//! Witness results come from the driver with hysteresis ([`Witness`]): promotion on a lost
//! peer needs [`Witness::Up`], demotion of an isolated active node needs [`Witness::Down`];
//! [`Witness::Unknown`] (not probed yet, or a single failed round) does neither. A node
//! never becomes active on a timeout alone when witnesses are configured and unreachable.

use serde::{Deserialize, Serialize};

/// The role of a node of the pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Deciding (at start).
    Init,
    /// The push outputs send.
    Active,
    /// The push outputs are built and send nothing.
    Passive,
}

impl Role {
    /// The name in the status and the events.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Init => "init",
            Self::Active => "active",
            Self::Passive => "passive",
        }
    }
}

/// What a node tells its peer in every heartbeat (and answers to one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// The node id.
    pub id: String,
    /// Its role.
    pub role: Role,
    /// Its `cluster.standby.priority`.
    pub priority: u32,
    /// It handed the role over by hand and does not take it back by rank.
    #[serde(default)]
    pub yielded: bool,
    /// A returning node with `preempt` asks the active peer to hand over.
    #[serde(default)]
    pub wants_preempt: bool,
    /// Identifies one run of the node (its start time on its own clock): a restarted node
    /// has another.
    #[serde(default)]
    pub incarnation: u64,
    /// Moves on every change of role or of `yielded` within one incarnation: a heartbeat
    /// answer that was under way during a switch (older than what the node already said)
    /// is not taken for its current state.
    #[serde(default)]
    pub seq: u64,
    /// `false` for `settle_ms` after the node stopped being active: its session outputs
    /// may still be ending their sessions.
    #[serde(default = "settled_default")]
    pub settled: bool,
}

fn settled_default() -> bool {
    true
}

/// The witness check as the driver judges it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Witness {
    /// No witnesses configured: a lost peer alone decides.
    Unconfigured,
    /// A majority answered in the last round.
    Up,
    /// No majority in the last rounds (the driver's hysteresis).
    Down,
    /// Not probed yet, or one failed round: neither promote nor demote on it.
    Unknown,
}

impl Witness {
    fn allows_promotion(self) -> bool {
        matches!(self, Self::Unconfigured | Self::Up)
    }
}

/// Why a role changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// At start the peer was active.
    PeerActive,
    /// At start the peer was passive.
    PeerPassive,
    /// Both decided at once; the rank chose.
    Rank,
    /// The peer did not answer and the witnesses were up (or none are configured).
    PeerUnreachable,
    /// The peer did not answer and the witnesses were down: this node is isolated.
    Isolated,
    /// The peer did not answer and the witnesses have not answered yet (not probed yet, or a
    /// single failed round): the node stays passive until they do. Not an isolation.
    WaitingForWitness,
    /// Two actives: the peer ranks higher.
    DualActive,
    /// Both passive; the peer handed the role over by hand.
    PeerYielded,
    /// Both passive; this node ranks higher.
    BothPassive,
    /// A returning peer with `preempt` that ranks higher asked for the role.
    Preempted,
    /// The peer handed the role over to this returning node (`preempt`).
    Preempt,
    /// Demoted by hand (`POST /api/v1/cluster/standby/switch`).
    ManualDemote,
    /// Promoted by hand.
    ManualPromote,
}

impl Reason {
    /// A sentence for logs and events.
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            Self::PeerActive => "the peer is active",
            Self::PeerPassive => "the peer is passive",
            Self::Rank => "both nodes started together and the rank decided",
            Self::PeerUnreachable => "the peer does not answer and the witnesses are reachable",
            Self::Isolated => "the peer does not answer and the witnesses are not reachable",
            Self::WaitingForWitness => "waiting for the first answer of the witnesses",
            Self::DualActive => "both nodes were active and the peer ranks higher",
            Self::PeerYielded => "the peer handed the role over",
            Self::BothPassive => "both nodes were passive and this node ranks higher",
            Self::Preempted => "the returning peer ranks higher and takes the role back",
            Self::Preempt => "the peer handed the role back to this node",
            Self::ManualDemote => "switched by hand",
            Self::ManualPromote => "switched by hand",
        }
    }
}

impl Reason {
    /// A short label for the dashboard.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::PeerActive => "Peer is active",
            Self::PeerPassive => "Peer is passive",
            Self::Rank => "Rank",
            Self::PeerUnreachable => "Peer unreachable",
            Self::Isolated => "Isolated",
            Self::WaitingForWitness => "Waiting for the witness",
            Self::DualActive => "Dual active",
            Self::PeerYielded => "Peer yielded",
            Self::BothPassive => "Both passive",
            Self::Preempted => "Preempted",
            Self::Preempt => "Preempt",
            Self::ManualDemote => "Demoted by hand",
            Self::ManualPromote => "Promoted by hand",
        }
    }
}

/// A change of role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    /// The role before.
    pub from: Role,
    /// The role now.
    pub to: Role,
    /// Why.
    pub reason: Reason,
}

/// The settings of the machine (from `cluster.standby`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Params {
    /// This node's id.
    pub id: String,
    /// `priority`.
    pub priority: u32,
    /// `preempt`.
    pub preempt: bool,
    /// `dead_after_ms`.
    pub dead_after_ms: u64,
    /// `preempt_delay_ms`: how long a returning node runs before it asks for the role.
    pub preempt_delay_ms: u64,
    /// How long a node that stopped being active reports itself unsettled.
    pub settle_ms: u64,
}

/// Whether `(pa, ia)` ranks above `(pb, ib)`: higher priority, then the lower id.
#[must_use]
pub fn outranks(pa: u32, ia: &str, pb: u32, ib: &str) -> bool {
    pa > pb || (pa == pb && ia < ib)
}

/// One node's state machine.
#[derive(Debug, Clone)]
pub struct Machine {
    params: Params,
    role: Role,
    started_ms: u64,
    since_ms: u64,
    last_heard_ms: Option<u64>,
    peer: Option<Report>,
    yielded: bool,
    incarnation: u64,
    seq: u64,
    /// Started while the peer was active (a returning node): may preempt.
    returning: bool,
    wants_preempt: bool,
    /// Promoted with `force`: the witnesses do not demote it while the peer is unheard.
    forced: bool,
    /// Until when the node reports itself unsettled.
    settle_until: u64,
    settled: bool,
    /// The streams that send only on the active node are on air (for preempt).
    ready: bool,
    last: Option<Change>,
}

impl Machine {
    /// A node that starts at `now_ms` (role [`Role::Init`]).
    #[must_use]
    pub fn new(params: Params, now_ms: u64) -> Self {
        Self {
            params,
            role: Role::Init,
            started_ms: now_ms,
            since_ms: now_ms,
            last_heard_ms: None,
            peer: None,
            yielded: false,
            incarnation: now_ms,
            seq: 0,
            returning: false,
            wants_preempt: false,
            forced: false,
            settle_until: 0,
            settled: true,
            ready: false,
            last: None,
        }
    }

    /// Whether this node's gated streams are on air (a returning node asks for the role
    /// only then).
    pub fn set_ready(&mut self, ready: bool) {
        self.ready = ready;
    }

    /// Whether the node was promoted with `force` and the peer has not been heard since.
    #[must_use]
    pub fn forced(&self) -> bool {
        self.forced
    }

    /// Takes new settings (priority, preempt and `dead_after_ms` apply live).
    pub fn set_params(&mut self, params: Params) {
        self.params = params;
    }

    /// The settings.
    #[must_use]
    pub fn params(&self) -> &Params {
        &self.params
    }

    /// The current role.
    #[must_use]
    pub fn role(&self) -> Role {
        self.role
    }

    /// Since when (clock of the caller) the node has its role.
    #[must_use]
    pub fn since_ms(&self) -> u64 {
        self.since_ms
    }

    /// The last change and why.
    #[must_use]
    pub fn last_change(&self) -> Option<Change> {
        self.last
    }

    /// Whether the node handed the role over by hand and has not forgotten it yet.
    #[must_use]
    pub fn yielded(&self) -> bool {
        self.yielded
    }

    /// The last report of the peer, whatever its age.
    #[must_use]
    pub fn peer(&self) -> Option<&Report> {
        self.peer.as_ref()
    }

    /// When the peer was heard last.
    #[must_use]
    pub fn last_heard_ms(&self) -> Option<u64> {
        self.last_heard_ms
    }

    /// Whether the peer was heard within `dead_after_ms`.
    #[must_use]
    pub fn peer_alive(&self, now_ms: u64) -> bool {
        self.last_heard_ms
            .is_some_and(|t| now_ms.saturating_sub(t) < self.params.dead_after_ms)
    }

    /// The report this node sends its peer.
    #[must_use]
    pub fn report(&self) -> Report {
        Report {
            id: self.params.id.clone(),
            role: self.role,
            priority: self.params.priority,
            yielded: self.yielded,
            wants_preempt: self.wants_preempt,
            incarnation: self.incarnation,
            seq: self.seq,
            settled: self.settled,
        }
    }

    /// Records a heartbeat of the peer (sent by it, or its answer to ours) at `now_ms`. A
    /// report that names this node itself is ignored; one older than the last report of the
    /// same incarnation (a heartbeat answer overtaken by a switch) counts as a sign of life
    /// but does not replace the newer state.
    pub fn observe(&mut self, report: Report, now_ms: u64) {
        if report.id == self.params.id {
            return;
        }
        self.last_heard_ms = Some(self.last_heard_ms.map_or(now_ms, |t| t.max(now_ms)));
        let stale = self
            .peer
            .as_ref()
            .is_some_and(|p| p.incarnation == report.incarnation && report.seq < p.seq);
        if !stale {
            self.peer = Some(report);
        }
    }

    fn outranks_peer(&self, peer: &Report) -> bool {
        outranks(
            self.params.priority,
            &self.params.id,
            peer.priority,
            &peer.id,
        )
    }

    /// Whether a returning node asks for the role now.
    fn may_preempt(&self, peer: &Report, now_ms: u64) -> bool {
        self.returning
            && self.params.preempt
            && self.outranks_peer(peer)
            && self.ready
            && now_ms.saturating_sub(self.started_ms) >= self.params.preempt_delay_ms
    }

    fn set(&mut self, to: Role, reason: Reason, now_ms: u64) -> Option<Change> {
        if to == self.role {
            return None;
        }
        if self.role == Role::Active {
            self.forced = false;
            self.settle_until = now_ms.saturating_add(self.params.settle_ms);
            self.settled = self.params.settle_ms == 0;
        }
        let change = Change {
            from: self.role,
            to,
            reason,
        };
        self.role = to;
        self.since_ms = now_ms;
        self.seq += 1;
        if to == Role::Active {
            self.yielded = false;
            self.returning = false;
            self.wants_preempt = false;
        }
        self.last = Some(change);
        Some(change)
    }

    /// Applies the rules at `now_ms` with the witness check `witness`; the change, if any.
    pub fn step(&mut self, now_ms: u64, witness: Witness) -> Option<Change> {
        let alive = self.peer_alive(now_ms);
        if now_ms >= self.settle_until {
            self.settled = true;
        }
        if alive {
            self.forced = false;
        }
        let peer = if alive { self.peer.clone() } else { None };
        match (self.role, peer) {
            (Role::Init, Some(p)) => match p.role {
                Role::Active => {
                    self.returning = true;
                    self.wants_preempt = self.may_preempt(&p, now_ms);
                    self.set(Role::Passive, Reason::PeerActive, now_ms)
                }
                // A peer that just stopped being active: wait until it settled.
                Role::Passive if !p.settled => None,
                Role::Passive => self.set(Role::Active, Reason::PeerPassive, now_ms),
                Role::Init => {
                    if self.outranks_peer(&p) {
                        self.set(Role::Active, Reason::Rank, now_ms)
                    } else {
                        self.set(Role::Passive, Reason::Rank, now_ms)
                    }
                }
            },
            (Role::Init, None) => {
                if now_ms.saturating_sub(self.started_ms) < self.params.dead_after_ms {
                    return None;
                }
                if witness.allows_promotion() {
                    self.set(Role::Active, Reason::PeerUnreachable, now_ms)
                } else if witness == Witness::Unknown {
                    // Never heard from the witnesses yet: not an isolation, just not decided.
                    self.set(Role::Passive, Reason::WaitingForWitness, now_ms)
                } else {
                    self.set(Role::Passive, Reason::Isolated, now_ms)
                }
            }
            (Role::Active, Some(p)) => match p.role {
                Role::Active if !self.outranks_peer(&p) => {
                    self.set(Role::Passive, Reason::DualActive, now_ms)
                }
                Role::Passive if p.wants_preempt && !self.outranks_peer(&p) => {
                    self.set(Role::Passive, Reason::Preempted, now_ms)
                }
                _ => None,
            },
            (Role::Active, None) => {
                if witness == Witness::Down && !self.forced {
                    self.set(Role::Passive, Reason::Isolated, now_ms)
                } else {
                    None
                }
            }
            (Role::Passive, Some(p)) => match p.role {
                Role::Active => {
                    self.yielded = false;
                    self.wants_preempt = self.may_preempt(&p, now_ms);
                    None
                }
                Role::Passive => {
                    if self.yielded || !p.settled {
                        None
                    } else if p.yielded {
                        self.set(Role::Active, Reason::PeerYielded, now_ms)
                    } else if self.outranks_peer(&p) {
                        let reason = if self.wants_preempt {
                            Reason::Preempt
                        } else {
                            Reason::BothPassive
                        };
                        self.set(Role::Active, reason, now_ms)
                    } else {
                        None
                    }
                }
                // The peer is deciding: it sees this node passive and becomes active.
                Role::Init => None,
            },
            (Role::Passive, None) => {
                self.yielded = false;
                self.returning = false;
                self.wants_preempt = false;
                if witness.allows_promotion() {
                    self.set(Role::Active, Reason::PeerUnreachable, now_ms)
                } else {
                    None
                }
            }
        }
    }

    /// Demotes this node by hand: passive, and it does not take the role back by rank
    /// until the peer is active or gone.
    pub fn demote(&mut self, now_ms: u64) -> Option<Change> {
        if !self.yielded {
            self.seq += 1;
        }
        self.yielded = true;
        self.returning = false;
        self.wants_preempt = false;
        self.set(Role::Passive, Reason::ManualDemote, now_ms)
    }

    /// Promotes this node by hand. The caller makes sure the peer is not active (it demoted
    /// it first, or the peer is down).
    pub fn promote(&mut self, now_ms: u64) -> Option<Change> {
        self.set(Role::Active, Reason::ManualPromote, now_ms)
    }

    /// Promotes this node by hand with `force` while the peer does not answer: the
    /// witnesses do not demote it until the peer is heard again.
    pub fn force_promote(&mut self, now_ms: u64) -> Option<Change> {
        let change = self.set(Role::Active, Reason::ManualPromote, now_ms);
        self.forced = true;
        change
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEAD: u64 = 1500;

    fn machine(id: &str, priority: u32, preempt: bool) -> Machine {
        Machine::new(
            Params {
                id: id.to_owned(),
                priority,
                preempt,
                dead_after_ms: DEAD,
                preempt_delay_ms: 0,
                settle_ms: 0,
            },
            0,
        )
    }

    fn ready(mut m: Machine) -> Machine {
        m.set_ready(true);
        m
    }

    fn report(id: &str, role: Role, priority: u32) -> Report {
        Report {
            id: id.to_owned(),
            role,
            priority,
            yielded: false,
            wants_preempt: false,
            incarnation: 0,
            seq: 0,
            settled: true,
        }
    }

    fn heard(m: &mut Machine, r: Report, now: u64) -> Option<Change> {
        m.observe(r, now);
        m.step(now, Witness::Up)
    }

    #[test]
    fn a_forced_promotion_holds_against_down_witnesses_until_the_peer_is_heard() {
        for witness in [Witness::Down, Witness::Unknown] {
            let mut m = machine("a", 100, false);
            m.step(DEAD, Witness::Down);
            assert_eq!(m.role(), Role::Passive);
            let c = m.force_promote(DEAD + 100).unwrap();
            assert_eq!(c.to, Role::Active);
            assert!(m.forced());
            for t in (DEAD + 200..DEAD + 10_000).step_by(100) {
                assert_eq!(m.step(t, witness), None, "{witness:?} at {t}");
            }
            // The peer is heard: normal rules again (it is active and ranks higher).
            let c = heard(&mut m, report("b", Role::Active, 500), DEAD + 10_000).unwrap();
            assert_eq!(c.reason, Reason::DualActive);
            assert!(!m.forced());
        }
        // Without force the isolated active node steps down.
        let mut m = machine("a", 100, false);
        m.step(DEAD, Witness::Down);
        m.promote(DEAD + 100);
        assert_eq!(
            m.step(DEAD + 200, Witness::Down).unwrap().reason,
            Reason::Isolated
        );
    }

    #[test]
    fn preempt_waits_for_the_delay_and_the_streams() {
        let params = Params {
            id: "a".into(),
            priority: 500,
            preempt: true,
            dead_after_ms: DEAD,
            preempt_delay_ms: 30_000,
            settle_ms: 0,
        };
        let mut a = Machine::new(params, 0);
        let b = report("b", Role::Active, 100);
        heard(&mut a, b.clone(), 100);
        assert_eq!(a.role(), Role::Passive);
        assert!(!a.report().wants_preempt, "not before the delay");
        heard(&mut a, b.clone(), 30_000);
        assert!(
            !a.report().wants_preempt,
            "not before the streams are on air"
        );
        a.set_ready(true);
        heard(&mut a, b.clone(), 29_000);
        assert!(!a.report().wants_preempt, "still inside the delay");
        heard(&mut a, b, 30_100);
        assert!(a.report().wants_preempt);
    }

    #[test]
    fn a_hand_over_waits_until_the_old_active_settled() {
        let settle = |id: &str, priority: u32, preempt: bool| {
            let mut m = Machine::new(
                Params {
                    id: id.into(),
                    priority,
                    preempt,
                    dead_after_ms: DEAD,
                    preempt_delay_ms: 0,
                    settle_ms: 400,
                },
                0,
            );
            m.set_ready(true);
            m
        };
        let mut a = settle("a", 500, true);
        let mut b = settle("b", 100, false);
        b.step(DEAD, Witness::Up);
        heard(&mut a, b.report(), 2000);
        assert!(a.report().wants_preempt);
        assert_eq!(
            heard(&mut b, a.report(), 2000).unwrap().reason,
            Reason::Preempted
        );
        assert!(!b.report().settled);
        // Not yet: the old active may still hold its sessions.
        assert_eq!(heard(&mut a, b.report(), 2100), None);
        assert_eq!(a.role(), Role::Passive);
        b.step(2400, Witness::Up);
        assert!(b.report().settled);
        let c = heard(&mut a, b.report(), 2400).unwrap();
        assert_eq!((c.to, c.reason), (Role::Active, Reason::Preempt));
        // A yielded node is waited for the same way.
        let mut x = settle("x", 500, false);
        let mut y = settle("y", 100, false);
        heard(&mut x, y.report(), 10);
        heard(&mut y, x.report(), 10);
        x.demote(1000);
        assert_eq!(heard(&mut y, x.report(), 1100), None);
        x.step(1400, Witness::Up);
        assert_eq!(
            heard(&mut y, x.report(), 1400).unwrap().reason,
            Reason::PeerYielded
        );
    }

    #[test]
    fn rank_is_priority_then_lower_id() {
        assert!(outranks(200, "b", 100, "a"));
        assert!(!outranks(100, "b", 200, "a"));
        assert!(outranks(100, "a", 100, "b"));
        assert!(!outranks(100, "b", 100, "a"));
    }

    #[test]
    fn init_waits_for_the_peer_then_decides_on_its_role() {
        let mut m = machine("a", 100, false);
        assert_eq!(m.step(DEAD - 1, Witness::Up), None);
        assert_eq!(m.role(), Role::Init);

        let mut m = machine("a", 100, false);
        let c = heard(&mut m, report("b", Role::Active, 50), 100).unwrap();
        assert_eq!(
            (c.from, c.to, c.reason),
            (Role::Init, Role::Passive, Reason::PeerActive)
        );

        let mut m = machine("a", 100, false);
        let c = heard(&mut m, report("b", Role::Passive, 500), 100).unwrap();
        assert_eq!((c.to, c.reason), (Role::Active, Reason::PeerPassive));
    }

    #[test]
    fn both_deciding_elect_by_priority_then_id() {
        let mut a = machine("a", 100, false);
        let mut b = machine("b", 200, false);
        assert_eq!(heard(&mut a, b.report(), 10).unwrap().to, Role::Passive);
        assert_eq!(
            heard(&mut b, report("a", Role::Init, 100), 10).unwrap().to,
            Role::Active
        );
        let mut a = machine("a", 100, false);
        let mut b = machine("b", 100, false);
        assert_eq!(heard(&mut a, b.report(), 10).unwrap().to, Role::Active);
        assert_eq!(
            heard(&mut b, report("a", Role::Init, 100), 10).unwrap().to,
            Role::Passive
        );
    }

    #[test]
    fn a_lonely_start_needs_the_witnesses() {
        let mut m = machine("a", 100, false);
        let c = m.step(DEAD, Witness::Up).unwrap();
        assert_eq!((c.to, c.reason), (Role::Active, Reason::PeerUnreachable));
        let mut m = machine("a", 100, false);
        let c = m.step(DEAD, Witness::Unconfigured).unwrap();
        assert_eq!(c.to, Role::Active);
        let mut m = machine("a", 100, false);
        let c = m.step(DEAD, Witness::Down).unwrap();
        assert_eq!((c.to, c.reason), (Role::Passive, Reason::Isolated));
        let mut m = machine("a", 100, false);
        let c = m.step(DEAD, Witness::Unknown).unwrap();
        assert_eq!((c.to, c.reason), (Role::Passive, Reason::WaitingForWitness));
        assert_eq!(c.reason.label(), "Waiting for the witness");
        assert_eq!(
            c.reason.describe(),
            "waiting for the first answer of the witnesses"
        );
        // An isolated passive node stays passive until the witnesses come back.
        assert_eq!(m.step(DEAD + 5000, Witness::Down), None);
        assert_eq!(m.step(DEAD + 5000, Witness::Unknown), None);
        assert_eq!(m.step(DEAD + 5100, Witness::Up).unwrap().to, Role::Active);
    }

    #[test]
    fn a_passive_node_takes_over_when_the_peer_is_lost_and_the_witnesses_answer() {
        let mut m = machine("b", 100, false);
        heard(&mut m, report("a", Role::Active, 200), 100);
        assert_eq!(m.role(), Role::Passive);
        assert_eq!(
            m.step(100 + DEAD - 1, Witness::Up),
            None,
            "not before dead_after"
        );
        assert_eq!(
            m.step(100 + DEAD, Witness::Down),
            None,
            "never on a timeout alone"
        );
        assert_eq!(m.step(100 + DEAD, Witness::Unknown), None);
        let c = m.step(100 + DEAD, Witness::Up).unwrap();
        assert_eq!((c.to, c.reason), (Role::Active, Reason::PeerUnreachable));
    }

    #[test]
    fn an_active_node_that_loses_peer_and_witnesses_demotes() {
        let mut m = machine("a", 100, false);
        heard(&mut m, report("b", Role::Passive, 100), 100);
        assert_eq!(m.role(), Role::Active);
        assert_eq!(m.step(100 + DEAD, Witness::Up), None);
        assert_eq!(m.step(100 + DEAD, Witness::Unknown), None);
        assert_eq!(m.step(100 + DEAD, Witness::Unconfigured), None);
        assert_eq!(m.step(150, Witness::Down), None, "the peer is still heard");
        let c = m.step(100 + DEAD, Witness::Down).unwrap();
        assert_eq!((c.to, c.reason), (Role::Passive, Reason::Isolated));
    }

    #[test]
    fn two_actives_resolve_to_the_higher_rank() {
        let mut a = machine("a", 100, false);
        a.step(DEAD, Witness::Up);
        let mut b = machine("b", 200, false);
        b.step(DEAD, Witness::Up);
        assert_eq!((a.role(), b.role()), (Role::Active, Role::Active));
        let (ra, rb) = (a.report(), b.report());
        let c = heard(&mut a, rb, 2000).unwrap();
        assert_eq!((c.to, c.reason), (Role::Passive, Reason::DualActive));
        assert_eq!(heard(&mut b, ra, 2000), None);
        assert_eq!(heard(&mut b, a.report(), 2300), None);
        assert_eq!(heard(&mut a, b.report(), 2300), None);
    }

    #[test]
    fn a_returning_node_stays_passive_without_preempt() {
        let mut a = machine("a", 500, false);
        heard(&mut a, report("b", Role::Active, 100), 100);
        assert_eq!(a.role(), Role::Passive);
        assert!(!a.report().wants_preempt);
        for t in (400..5000).step_by(300) {
            assert_eq!(heard(&mut a, report("b", Role::Active, 100), t), None);
        }
    }

    #[test]
    fn preempt_hands_over_without_two_actives() {
        let mut a = ready(machine("a", 500, true));
        let mut b = machine("b", 100, false);
        b.step(DEAD, Witness::Up);
        assert_eq!(b.role(), Role::Active);
        // `a` comes back: passive, asks for the role.
        heard(&mut a, b.report(), 2000);
        assert_eq!(a.role(), Role::Passive);
        assert!(a.report().wants_preempt);
        // `b` hands over.
        let c = heard(&mut b, a.report(), 2000).unwrap();
        assert_eq!((c.to, c.reason), (Role::Passive, Reason::Preempted));
        // `a` takes it.
        let c = heard(&mut a, b.report(), 2300).unwrap();
        assert_eq!((c.to, c.reason), (Role::Active, Reason::Preempt));
        assert!(!a.report().wants_preempt);
        assert_eq!(heard(&mut b, a.report(), 2300), None);
        // A lower-ranked returning node with preempt does not ask.
        let mut low = ready(machine("c", 50, true));
        heard(&mut low, report("d", Role::Active, 100), 100);
        assert!(!low.report().wants_preempt);
        // A passive peer that asks but ranks lower is ignored.
        let mut top = machine("e", 500, false);
        heard(&mut top, report("f", Role::Passive, 1), 100);
        assert_eq!(top.role(), Role::Active);
        let mut ask = report("f", Role::Passive, 1);
        ask.wants_preempt = true;
        assert_eq!(heard(&mut top, ask, 400), None);
    }

    #[test]
    fn both_passive_pick_one() {
        // Neither yielded: the rank.
        let mut a = machine("a", 100, false);
        a.step(DEAD, Witness::Down);
        assert_eq!(a.role(), Role::Passive);
        let c = heard(&mut a, report("b", Role::Passive, 50), 2000).unwrap();
        assert_eq!((c.to, c.reason), (Role::Active, Reason::BothPassive));
        let mut b = machine("b", 50, false);
        b.step(DEAD, Witness::Down);
        assert_eq!(heard(&mut b, report("a", Role::Passive, 100), 2000), None);
        // A peer that yielded: this node, whatever the rank.
        let mut y = report("a", Role::Passive, 100);
        y.yielded = true;
        let c = heard(&mut b, y, 2300).unwrap();
        assert_eq!((c.to, c.reason), (Role::Active, Reason::PeerYielded));
    }

    #[test]
    fn a_manual_switch_sticks() {
        let mut a = machine("a", 500, true);
        let mut b = machine("b", 100, false);
        heard(&mut a, b.report(), 10);
        heard(&mut b, a.report(), 10);
        assert_eq!((a.role(), b.role()), (Role::Active, Role::Passive));
        let c = a.demote(1000).unwrap();
        assert_eq!((c.to, c.reason), (Role::Passive, Reason::ManualDemote));
        assert!(a.report().yielded);
        // Before the promote arrives `a` does not take the role back by rank.
        assert_eq!(heard(&mut a, b.report(), 1100), None);
        let c = b.promote(1100).unwrap();
        assert_eq!((c.to, c.reason), (Role::Active, Reason::ManualPromote));
        assert_eq!(heard(&mut b, a.report(), 1200), None);
        assert_eq!(heard(&mut a, b.report(), 1200), None);
        assert!(!a.report().yielded, "forgotten once the peer is active");
        // `a` has preempt but is not returning: it stays passive.
        for t in (1500..6000).step_by(300) {
            assert_eq!(heard(&mut a, b.report(), t), None);
            assert!(!a.report().wants_preempt);
        }
        // Without the promote the peer takes the role from a yielded node by itself.
        let mut a = machine("a", 500, false);
        let mut b = machine("b", 100, false);
        heard(&mut a, b.report(), 10);
        heard(&mut b, a.report(), 10);
        a.demote(1000);
        let c = heard(&mut b, a.report(), 1100).unwrap();
        assert_eq!((c.to, c.reason), (Role::Active, Reason::PeerYielded));
        // A yielded node whose peer dies takes the role back (with the witnesses).
        let mut a = machine("a", 500, false);
        heard(&mut a, report("b", Role::Passive, 1), 10);
        a.demote(100);
        assert_eq!(a.step(100 + DEAD, Witness::Up).unwrap().to, Role::Active);
    }

    #[test]
    fn a_passive_node_waits_for_a_deciding_peer_and_an_active_node_keeps_its_role() {
        let mut a = machine("a", 1, false);
        heard(&mut a, report("b", Role::Passive, 100), 10);
        assert_eq!(a.role(), Role::Active);
        assert_eq!(heard(&mut a, report("b", Role::Init, 100), 400), None);
        let mut b = machine("b", 100, false);
        heard(&mut b, report("a", Role::Active, 1), 10);
        assert_eq!(b.role(), Role::Passive);
        assert_eq!(heard(&mut b, report("a", Role::Init, 1), 400), None);
    }

    /// A heartbeat answer that was under way while the peer stepped down arrives after the
    /// answer of the demote: it does not make this freshly promoted node see two actives.
    #[test]
    fn a_stale_answer_from_before_a_switch_is_not_taken() {
        let mut a = machine("a", 500, false);
        let mut b = machine("b", 100, false);
        heard(&mut a, b.report(), 10);
        heard(&mut b, a.report(), 10);
        assert_eq!((a.role(), b.role()), (Role::Active, Role::Passive));
        let in_flight = a.report();
        a.demote(1000);
        b.observe(a.report(), 1000);
        b.promote(1000);
        // The old answer (a active) comes in late.
        assert_eq!(heard(&mut b, in_flight, 1010), None);
        assert_eq!(b.role(), Role::Active);
        assert_eq!(b.peer().unwrap().role, Role::Passive);
        assert!(b.peer_alive(1010));
        // A restarted peer (another incarnation) starts at seq 0 and is taken at once.
        let fresh = Machine::new(a.params().clone(), 5000);
        b.observe(fresh.report(), 5000);
        assert_eq!(b.peer().unwrap().role, Role::Init);
    }

    #[test]
    fn its_own_report_is_ignored_and_a_stale_heartbeat_does_not_move_time_back() {
        let mut a = machine("a", 1, false);
        a.observe(report("a", Role::Active, 1), 10);
        assert_eq!(a.last_heard_ms(), None);
        a.observe(report("b", Role::Active, 1), 500);
        a.observe(report("b", Role::Active, 1), 400);
        assert_eq!(a.last_heard_ms(), Some(500));
        assert!(a.peer_alive(500 + DEAD - 1));
        assert!(!a.peer_alive(500 + DEAD));
    }

    /// Every (role, peer view, witness) combination yields a role the rules allow, and a
    /// change is reported exactly when the role moved.
    #[test]
    fn every_transition_is_covered() {
        let roles = [Role::Init, Role::Active, Role::Passive];
        let witnesses = [
            Witness::Unconfigured,
            Witness::Up,
            Witness::Down,
            Witness::Unknown,
        ];
        let mut seen = std::collections::BTreeSet::new();
        for start in roles {
            for peer in [
                None,
                Some(Role::Init),
                Some(Role::Active),
                Some(Role::Passive),
            ] {
                for witness in witnesses {
                    for (mine, theirs) in [(100, 50), (50, 100)] {
                        let mut m = machine("a", mine, false);
                        // Bring the machine into `start`.
                        match start {
                            Role::Init => {}
                            Role::Active => {
                                m.promote(0);
                            }
                            Role::Passive => {
                                m.observe(report("b", Role::Active, theirs), 0);
                                m.step(0, Witness::Up);
                                assert_eq!(m.role(), Role::Passive);
                            }
                        }
                        let now = 10_000;
                        if let Some(r) = peer {
                            m.observe(report("b", r, theirs), now);
                        }
                        let before = m.role();
                        let change = m.step(now, witness);
                        assert_eq!(change.is_some(), m.role() != before);
                        let rank = mine > theirs;
                        let expected = match (before, peer) {
                            (Role::Init, Some(Role::Active)) => Role::Passive,
                            (Role::Init, Some(Role::Passive)) => Role::Active,
                            (Role::Init, Some(Role::Init)) => {
                                if rank {
                                    Role::Active
                                } else {
                                    Role::Passive
                                }
                            }
                            (Role::Init | Role::Passive, None) => {
                                if witness.allows_promotion() {
                                    Role::Active
                                } else {
                                    Role::Passive
                                }
                            }
                            (Role::Active, Some(Role::Active)) => {
                                if rank {
                                    Role::Active
                                } else {
                                    Role::Passive
                                }
                            }
                            (Role::Active, None) => {
                                if witness == Witness::Down {
                                    Role::Passive
                                } else {
                                    Role::Active
                                }
                            }
                            (Role::Active, Some(_)) => Role::Active,
                            (Role::Passive, Some(Role::Passive)) => {
                                if rank {
                                    Role::Active
                                } else {
                                    Role::Passive
                                }
                            }
                            (Role::Passive, Some(_)) => Role::Passive,
                        };
                        assert_eq!(
                            m.role(),
                            expected,
                            "{start:?} peer {peer:?} {witness:?} rank {rank}"
                        );
                        seen.insert((before.as_str(), m.role().as_str()));
                    }
                }
            }
        }
        // Every edge of the graph was taken.
        for edge in [
            ("init", "active"),
            ("init", "passive"),
            ("active", "active"),
            ("active", "passive"),
            ("passive", "active"),
            ("passive", "passive"),
        ] {
            assert!(seen.contains(&edge), "{edge:?} not covered");
        }
    }
}
