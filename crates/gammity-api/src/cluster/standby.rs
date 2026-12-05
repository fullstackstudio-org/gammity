//! The hot-standby pair (task 15.12, AD-56, AD-57): the driver around the pure
//! [`super::standby_machine::Machine`].
//!
//! - **Heartbeat**: every [`HEARTBEAT`] each node posts its [`Report`] to the other
//!   (`POST /cluster/v1/standby/heartbeat`, cluster-signed like every node-to-node request)
//!   and gets the other's report back, so each exchange informs both sides.
//! - **Witnesses**: every [`WITNESS_EVERY`] every `cluster.standby.witness` target is probed
//!   (TCP connect, or an HTTP GET answered below 500) within [`WITNESS_TIMEOUT`]. A majority in
//!   the last round is [`Witness::Up`]; no majority in the last two rounds is
//!   [`Witness::Down`]; anything else is [`Witness::Unknown`].
//! - **Steps**: the machine is stepped every [`TICK`] and after every heartbeat, so a lost
//!   peer is noticed within `dead_after_ms` plus one tick.
//! - **The active gate**: the role drives one [`Gates`] whose cells are all open while
//!   active and all closed otherwise ([`Gates::set_all`]); the wiring hands a cell of it to
//!   every output that sends only on the active node (`outputs[].standby`, default for push
//!   outputs), so it is the same send gate as the cluster fence of task 15.7 and costs one
//!   atomic load per flush. The same state is a `watch<bool>` ([`Standby::active`]) for the
//!   Simulcrypt channels, which connect only while active.
//! - **By hand**: `POST /api/v1/cluster/standby/switch` ([`switch`]) demotes the active node
//!   (`POST /cluster/v1/standby/demote` when it is the peer) and only then promotes the other.
//!
//! Every change is logged, raised as `standby_active` / `standby_passive` and counted.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::future::join_all;
use gammity_config::model::{Cluster, ClusterStandby, WitnessTarget};
use gammity_core::StreamId;
use gammity_core::gate::{CLOSED, Gates, OPEN};
use gammity_core::{StreamEvent, StreamEventKind};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::standby_machine::{Change, Machine, Params, Report, Role, Witness};
use super::{ClusterService, PREFIX, clock};
use crate::ApiState;
use crate::dto::{StandbyPeerView, StandbyRole, StandbyView, StandbyWitnessView};

/// Interval of the heartbeat between the two nodes.
pub const HEARTBEAT: Duration = Duration::from_millis(300);
/// Longest a heartbeat may take.
const HEARTBEAT_TIMEOUT: Duration = Duration::from_millis(280);
/// Interval of the steps of the machine.
pub const TICK: Duration = Duration::from_millis(100);
/// Interval of the witness rounds.
pub const WITNESS_EVERY: Duration = Duration::from_millis(500);
/// Longest a witness probe may take.
pub const WITNESS_TIMEOUT: Duration = Duration::from_millis(400);
/// Largest heartbeat answer accepted.
const ANSWER_LIMIT: usize = 16 * 1024;
/// How long a node that stopped being active needs before the other may send: its gated
/// connection-based outputs (SRT caller, RTMP and HTTP push, modulator) end their session
/// after [`gammity_core::gate::SESSION_STOP`] of a closed gate, plus a margin for the
/// flushes under way. A demoted node answers the switch only after it, and reports itself
/// unsettled for it (so a preempt hand-over waits as well).
pub const SETTLE: Duration =
    Duration::from_millis(gammity_core::gate::SESSION_STOP.as_millis() as u64 + 150);

/// The witness results.
#[derive(Debug, Default)]
struct WitnessState {
    /// Per target: whether it answered in the last round.
    last: Vec<Option<bool>>,
    /// Majority in the last round and the round before (`None` before them).
    rounds: [Option<bool>; 2],
}

impl WitnessState {
    fn judge(&self, configured: bool) -> Witness {
        if !configured {
            return Witness::Unconfigured;
        }
        match self.rounds {
            [Some(true), _] => Witness::Up,
            [Some(false), Some(false)] => Witness::Down,
            _ => Witness::Unknown,
        }
    }
}

#[derive(Debug)]
struct Inner {
    own: String,
    peer: String,
    machine: Mutex<Machine>,
    witnesses: Vec<(String, Option<WitnessTarget>)>,
    witness: Mutex<WitnessState>,
    gates: Arc<Gates>,
    active: watch::Sender<bool>,
    hold: gammity_core::gate::StandbyHold,
    transitions: AtomicU64,
    /// Why the last heartbeat to the peer failed (`None` after a good one).
    peer_error: Mutex<Option<String>>,
    /// Unix milliseconds minus the machine's clock, for status times.
    unix_offset: i128,
}

/// The hot-standby pair of this node. Cheap to clone; clones share state.
#[derive(Debug, Clone)]
pub struct Standby {
    inner: Arc<Inner>,
}

fn params(own: &str, sb: &ClusterStandby) -> Params {
    Params {
        id: own.to_owned(),
        priority: sb.priority,
        preempt: sb.preempt,
        dead_after_ms: u64::from(sb.dead_after_ms),
        preempt_delay_ms: u64::from(sb.preempt_delay_ms),
        settle_ms: u64::try_from(SETTLE.as_millis()).unwrap_or(400),
    }
}

fn dto_role(role: Role) -> StandbyRole {
    match role {
        Role::Init => StandbyRole::Init,
        Role::Active => StandbyRole::Active,
        Role::Passive => StandbyRole::Passive,
    }
}

/// The body of `POST /cluster/v1/standby/demote` and `/promote`: the caller's own report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandBody {
    /// The report of the node that asks.
    pub from: Report,
}

impl Standby {
    /// The pair of `cluster` (which has `standby`); `None` without one.
    #[must_use]
    pub fn new(cluster: &Cluster) -> Option<Self> {
        let sb = cluster.standby.as_ref()?;
        let now = clock::now_ms();
        let unix_offset = i128::from(crate::peer::auth::now_ms()) - i128::from(now);
        let active = watch::channel(false).0;
        Some(Self {
            inner: Arc::new(Inner {
                own: cluster.id.clone(),
                peer: sb.peer.clone(),
                machine: Mutex::new(Machine::new(params(&cluster.id, sb), now)),
                witnesses: sb
                    .witness
                    .iter()
                    .map(|w| (w.clone(), WitnessTarget::parse(w).ok()))
                    .collect(),
                witness: Mutex::new(WitnessState {
                    last: vec![None; sb.witness.len()],
                    rounds: [None, None],
                }),
                gates: Arc::new(Gates::new(clock::now_ms)),
                hold: gammity_core::gate::StandbyHold::new(active.subscribe()),
                active,
                transitions: AtomicU64::new(0),
                peer_error: Mutex::new(None),
                unix_offset,
            }),
        })
    }

    fn machine(&self) -> MutexGuard<'_, Machine> {
        self.inner
            .machine
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The active gate: the cells of the outputs that send only on the active node.
    #[must_use]
    pub fn gates(&self) -> Arc<Gates> {
        Arc::clone(&self.inner.gates)
    }

    /// The Simulcrypt-scrambled streams this node refuses to pull clients while passive.
    #[must_use]
    pub fn hold(&self) -> gammity_core::gate::StandbyHold {
        self.inner.hold.clone()
    }

    /// `true` while this node is active (for the Simulcrypt channels).
    #[must_use]
    pub fn active(&self) -> watch::Receiver<bool> {
        self.inner.active.subscribe()
    }

    /// This node's role.
    #[must_use]
    pub fn role(&self) -> Role {
        self.machine().role()
    }

    /// The peer's node id.
    #[must_use]
    pub fn peer(&self) -> &str {
        &self.inner.peer
    }

    /// Role changes since the start.
    #[must_use]
    pub fn transitions(&self) -> u64 {
        self.inner.transitions.load(Ordering::Relaxed)
    }

    /// While this node is active: a number that names this stint of being active (the role
    /// changes so far, read under the lock of the machine, so it cannot move between the role
    /// and the count). The alignment decider of the pair runs on the active node and is made
    /// anew for every stint (cluster alignment, Task 13).
    #[must_use]
    pub fn active_stint(&self) -> Option<u64> {
        let machine = self.machine();
        (machine.role() == Role::Active).then(|| self.transitions())
    }

    /// Whether the peer was heard within `dead_after_ms`.
    #[must_use]
    pub fn peer_up(&self) -> bool {
        self.machine().peer_alive(clock::now_ms())
    }

    /// The peer, when it is heard and says it is active while this node is not: the node
    /// that decides alignment for the pair.
    #[must_use]
    pub fn active_peer(&self) -> Option<&str> {
        let machine = self.machine();
        let active = machine.role() != Role::Active
            && machine.peer_alive(clock::now_ms())
            && machine.peer().is_some_and(|p| p.role == Role::Active);
        active.then_some(self.inner.peer.as_str())
    }

    fn witness(&self) -> Witness {
        self.inner
            .witness
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .judge(!self.inner.witnesses.is_empty())
    }

    /// Makes the data plane follow a change: the gate first, then the watch, the log, the
    /// event and the counter.
    fn apply(&self, change: Change, api: Option<&ApiState>) {
        let active = change.to == Role::Active;
        self.inner.gates.set_all(if active { OPEN } else { CLOSED });
        self.inner.active.send_replace(active);
        self.inner.transitions.fetch_add(1, Ordering::Relaxed);
        let reason = change.reason.describe();
        if active {
            tracing::warn!(
                from = change.from.as_str(),
                peer = %self.inner.peer,
                "standby: this node is active now: {reason}"
            );
        } else {
            tracing::warn!(
                from = change.from.as_str(),
                peer = %self.inner.peer,
                "standby: this node is {} now: {reason}",
                change.to.as_str()
            );
        }
        if let Some(api) = api {
            api.runtime().events().send(StreamEvent {
                stream: StreamId::new(""),
                kind: if active {
                    StreamEventKind::StandbyActive
                } else {
                    StreamEventKind::StandbyPassive
                },
                input: Some(self.inner.own.clone()),
                from: Some(change.from.as_str().to_owned()),
                reason: reason.to_owned(),
                at_ms: crate::peer::auth::now_ms(),
                switch: None,
            });
        }
    }

    /// Steps the machine (under its lock) and applies a change.
    fn step_with(
        &self,
        api: Option<&ApiState>,
        f: impl FnOnce(&mut Machine, u64) -> Option<Change>,
    ) {
        let witness = self.witness();
        let mut machine = self.machine();
        let now = clock::now_ms();
        let mut change = f(&mut machine, now);
        if let Some(c) = machine.step(now, witness) {
            // A rule fired right after what `f` did: report where it ended.
            change = Some(match change {
                Some(first) => Change {
                    from: first.from,
                    to: c.to,
                    reason: c.reason,
                },
                None => c,
            });
        }
        if let Some(c) = change.filter(|c| c.from != c.to) {
            self.apply(c, api);
        }
    }

    /// Records a heartbeat of the peer and answers with this node's report.
    pub fn on_heartbeat(&self, report: Report, api: Option<&ApiState>) -> Report {
        self.step_with(api, |m, now| {
            m.observe(report, now);
            None
        });
        self.machine().report()
    }

    /// The peer demotes this node by hand (`POST /cluster/v1/standby/demote`).
    pub async fn on_demote(&self, from: Report, api: Option<&ApiState>) -> Report {
        self.demote_local(Some(from), api).await
    }

    async fn demote_local(&self, from: Option<Report>, api: Option<&ApiState>) -> Report {
        let was_active = {
            let mut machine = self.machine();
            let now = clock::now_ms();
            if let Some(r) = from {
                machine.observe(r, now);
            }
            let was_active = machine.role() == Role::Active;
            if let Some(c) = machine.demote(now) {
                // Under the lock, so no step slips in between the role and the gates.
                self.apply(c, api);
            }
            was_active
        };
        if was_active {
            // The session outputs end their sessions before the other node may send.
            tokio::time::sleep(SETTLE).await;
        }
        self.step_with(api, |_, _| None);
        self.machine().report()
    }

    /// The peer promotes this node by hand after it demoted itself
    /// (`POST /cluster/v1/standby/promote`). Refused while the peer still says it is active.
    pub fn on_promote(&self, from: Report, api: Option<&ApiState>) -> Result<Report, String> {
        if from.role == Role::Active {
            return Err("the peer is still active".to_owned());
        }
        let mut machine = self.machine();
        let now = clock::now_ms();
        machine.observe(from, now);
        if let Some(c) = machine.promote(now) {
            // Under the lock, so no step slips in between the role and the gates.
            self.apply(c, api);
        }
        Ok(machine.report())
    }

    /// Records the outcome of a heartbeat to the peer (logged when it changes).
    fn note_peer_error(&self, error: Option<String>) {
        let mut slot = self
            .inner
            .peer_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *slot != error {
            match &error {
                Some(e) => {
                    tracing::warn!(peer = %self.inner.peer, "standby: heartbeat to the peer failed: {e}")
                }
                None => {
                    tracing::info!(peer = %self.inner.peer, "standby: the peer answers its heartbeat again")
                }
            }
            *slot = error;
        }
    }

    /// `GET /api/v1/cluster/standby`.
    #[must_use]
    pub fn view(&self) -> StandbyView {
        let machine = self.machine();
        let now = clock::now_ms();
        let peer = machine.peer();
        let witness = self
            .inner
            .witness
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let judged = witness.judge(!self.inner.witnesses.is_empty());
        let unix = |t: u64| u64::try_from(i128::from(t) + self.inner.unix_offset).unwrap_or(0);
        StandbyView {
            node: self.inner.own.clone(),
            role: dto_role(machine.role()),
            since_ms: unix(machine.since_ms()),
            reason: machine
                .last_change()
                .map(|c| c.reason.describe().to_owned()),
            priority: machine.params().priority,
            preempt: machine.params().preempt,
            dead_after_ms: machine.params().dead_after_ms,
            yielded: machine.yielded(),
            peer: StandbyPeerView {
                id: self.inner.peer.clone(),
                up: machine.peer_alive(now),
                role: peer.map(|p| dto_role(p.role)),
                priority: peer.map(|p| p.priority),
                heard_ms_ago: machine.last_heard_ms().map(|t| now.saturating_sub(t)),
                error: self
                    .inner
                    .peer_error
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone(),
            },
            forced: machine.forced(),
            witnesses: self
                .inner
                .witnesses
                .iter()
                .zip(witness.last.iter())
                .map(|((target, _), reachable)| StandbyWitnessView {
                    target: target.clone(),
                    reachable: *reachable,
                })
                .collect(),
            witness: match judged {
                Witness::Unconfigured => "unconfigured",
                Witness::Up => "up",
                Witness::Down => "down",
                Witness::Unknown => "unknown",
            }
            .to_owned(),
            transitions: self.transitions(),
        }
    }

    /// Starts the heartbeat, the steps and the witness rounds; they stop on `cancel`.
    pub fn spawn(&self, svc: &ClusterService, api: &ApiState, cancel: &CancellationToken) {
        let this = self.clone();
        let (s, a, c) = (svc.clone(), api.clone(), cancel.clone());
        tokio::spawn(async move { this.heartbeat_loop(&s, &a, c).await });
        let this = self.clone();
        let (a, c) = (api.clone(), cancel.clone());
        tokio::spawn(async move { this.tick_loop(&a, c).await });
        if !self.inner.witnesses.is_empty() {
            let this = self.clone();
            let c = cancel.clone();
            tokio::spawn(async move { this.witness_loop(c).await });
        }
    }

    async fn heartbeat_loop(
        &self,
        svc: &ClusterService,
        api: &ApiState,
        cancel: CancellationToken,
    ) {
        let mut tick = tokio::time::interval(HEARTBEAT);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            let report = self.machine().report();
            match call_peer::<Report>(
                svc,
                &self.inner.peer,
                "heartbeat",
                &report,
                HEARTBEAT_TIMEOUT,
            )
            .await
            {
                Ok(answer) => {
                    self.note_peer_error(None);
                    self.step_with(Some(api), |m, now| {
                        m.observe(answer, now);
                        None
                    });
                }
                Err(e) => self.note_peer_error(Some(e)),
            }
        }
    }

    async fn tick_loop(&self, api: &ApiState, cancel: CancellationToken) {
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            let ready = gated_streams_on_air(api);
            self.step_with(Some(api), |m, _| {
                m.set_ready(ready);
                None
            });
        }
    }

    async fn witness_loop(&self, cancel: CancellationToken) {
        crate::auth::backend::install_crypto_provider();
        let http = reqwest::Client::builder()
            .timeout(WITNESS_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .ok();
        let mut tick = tokio::time::interval(WITNESS_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            let results = join_all(
                self.inner
                    .witnesses
                    .iter()
                    .map(|(_, target)| probe(target.as_ref(), http.as_ref())),
            )
            .await;
            let reachable = results.iter().filter(|r| **r).count();
            let majority = reachable * 2 > results.len();
            let mut state = self
                .inner
                .witness
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let before = state.rounds[0];
            state.last = results.into_iter().map(Some).collect();
            state.rounds = [Some(majority), state.rounds[0]];
            if before.is_some() && before != Some(majority) {
                if majority {
                    tracing::info!("standby: a majority of the witnesses answers again");
                } else {
                    tracing::warn!(
                        "standby: only {reachable} of {} witnesses answer",
                        self.inner.witnesses.len()
                    );
                }
            }
        }
    }
}

/// Whether every enabled stream with an output that sends only on the active node is on
/// air here (a returning node with `preempt` asks for the role only then).
fn gated_streams_on_air(api: &ApiState) -> bool {
    let config = api.config().config();
    let rows = api.hub().rows();
    config
        .streams
        .iter()
        .filter(|s| s.enabled && s.outputs.iter().any(|o| o.enabled() && o.active_only()))
        .all(|s| {
            rows.iter()
                .any(|r| r.id == s.id && r.status == crate::dto::StreamState::Onair)
        })
}

/// Probes one witness within [`WITNESS_TIMEOUT`].
async fn probe(target: Option<&WitnessTarget>, http: Option<&reqwest::Client>) -> bool {
    match target {
        None => false,
        Some(WitnessTarget::Tcp { host, port }) => matches!(
            tokio::time::timeout(
                WITNESS_TIMEOUT,
                tokio::net::TcpStream::connect((host.as_str(), *port))
            )
            .await,
            Ok(Ok(_))
        ),
        Some(WitnessTarget::Http(url)) => match http {
            Some(client) => client
                .get(url)
                .send()
                .await
                .is_ok_and(|r| r.status().as_u16() < 500),
            None => false,
        },
    }
}

/// A signed `POST /cluster/v1/standby/{what}` to the peer.
async fn call_peer<T: serde::de::DeserializeOwned>(
    svc: &ClusterService,
    peer: &str,
    what: &str,
    body: &impl Serialize,
    timeout: Duration,
) -> Result<T, String> {
    let cluster = svc.current();
    let node = cluster
        .node(peer)
        .ok_or_else(|| format!("no cluster node {peer:?}"))?;
    let path = format!("{PREFIX}/standby/{what}");
    let call = svc.call(peer, &node.url, &path, ANSWER_LIMIT, timeout);
    svc.client()
        .post_json::<_, T>(&call, body)
        .await
        .map(|(t, _)| t)
        .map_err(|e| match e.signed_status() {
            Some(404) => "the peer answers but is not in standby mode (no cluster.standby there, or another peer)".to_owned(),
            _ => format!("{e:?}"),
        })
}

/// What a switch does, from what this node knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwitchPlan {
    /// Refuse: the peer does not answer.
    PeerDown,
    /// Refuse: this node is active and the peer does not answer.
    NoActive,
    /// Promote this node with `force` (the peer does not answer).
    ForcePromote,
    /// Demote this node, then promote the peer.
    DemoteHere,
    /// Demote the peer (whatever this node believes its role is), then promote this node.
    DemotePeer,
}

/// The plan of a switch. A non-active node always asks the peer to step down first: its
/// copy of the peer's role may be a heartbeat old.
fn switch_plan(me: Role, peer_alive: bool, force: bool) -> SwitchPlan {
    match (peer_alive, me) {
        (false, _) if !force => SwitchPlan::PeerDown,
        (false, Role::Active) => SwitchPlan::NoActive,
        (false, _) => SwitchPlan::ForcePromote,
        (true, Role::Active) => SwitchPlan::DemoteHere,
        (true, _) => SwitchPlan::DemotePeer,
    }
}

/// Why a switch was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchError {
    /// The peer is down and `force` was not given.
    PeerDown,
    /// The switch would leave no active node.
    NoActive(String),
    /// The peer did not take its part.
    Peer(String),
}

impl SwitchError {
    /// A message for people.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::PeerDown => "the peer does not answer: a switch now could leave two actives or none; repeat with \"force\": true to promote this node anyway".to_owned(),
            Self::NoActive(why) | Self::Peer(why) => why.clone(),
        }
    }
}

/// `POST /api/v1/cluster/standby/switch`: moves the active role to the other node, demoting
/// first and promoting after. With the peer down it is refused unless `force`, which then
/// only promotes this node (a passive node kept passive by its witnesses, for example).
pub async fn switch(
    svc: &ClusterService,
    sb: &Standby,
    api: &ApiState,
    force: bool,
) -> Result<StandbyView, SwitchError> {
    let (me, peer_alive) = {
        let m = sb.machine();
        let now = clock::now_ms();
        (m.role(), m.peer_alive(now))
    };
    match switch_plan(me, peer_alive, force) {
        SwitchPlan::PeerDown => return Err(SwitchError::PeerDown),
        SwitchPlan::NoActive => {
            return Err(SwitchError::NoActive(
                "this node is active and the peer does not answer: demoting it would leave no active node".to_owned(),
            ));
        }
        SwitchPlan::ForcePromote => {
            sb.step_with(Some(api), |m, now| m.force_promote(now));
            return Ok(sb.view());
        }
        SwitchPlan::DemoteHere | SwitchPlan::DemotePeer => {}
    }
    if me == Role::Active {
        let mine = sb.demote_local(None, Some(api)).await;
        // The peer also takes over by itself on the next heartbeat (it sees this node
        // yielded), so a lost promote only costs one heartbeat.
        match call_peer::<Report>(
            svc,
            &sb.inner.peer,
            "promote",
            &HandBody { from: mine },
            HEARTBEAT * 3,
        )
        .await
        {
            Ok(answer) => sb.step_with(Some(api), |m, now| {
                m.observe(answer, now);
                None
            }),
            Err(e) => tracing::warn!(
                "standby: the peer did not take the promote ({e}); it takes over on the next heartbeat"
            ),
        }
        return Ok(sb.view());
    }
    // Always ask the peer to step down first (harmless when it is passive): this node's
    // copy of its role may be stale. It answers once its session outputs have settled.
    let mine = sb.machine().report();
    let answer = call_peer::<Report>(
        svc,
        &sb.inner.peer,
        "demote",
        &HandBody { from: mine },
        HEARTBEAT * 3 + SETTLE,
    )
    .await
    .map_err(|e| SwitchError::Peer(format!("the peer did not step down: {e}")))?;
    if answer.role == Role::Active {
        return Err(SwitchError::Peer("the peer is still active".to_owned()));
    }
    sb.step_with(Some(api), |m, now| {
        m.observe(answer, now);
        m.promote(now)
    });
    Ok(sb.view())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_switch_on_a_non_active_node_always_demotes_the_peer_first() {
        // Whatever this node believes about the peer (a stale passive, say), it asks the
        // peer to step down before it promotes itself.
        for me in [Role::Init, Role::Passive] {
            assert_eq!(switch_plan(me, true, false), SwitchPlan::DemotePeer);
            assert_eq!(switch_plan(me, true, true), SwitchPlan::DemotePeer);
            assert_eq!(switch_plan(me, false, true), SwitchPlan::ForcePromote);
            assert_eq!(switch_plan(me, false, false), SwitchPlan::PeerDown);
        }
        assert_eq!(
            switch_plan(Role::Active, true, false),
            SwitchPlan::DemoteHere
        );
        assert_eq!(switch_plan(Role::Active, false, true), SwitchPlan::NoActive);
        assert_eq!(
            switch_plan(Role::Active, false, false),
            SwitchPlan::PeerDown
        );
        assert!(SETTLE > gammity_core::gate::SESSION_STOP);
    }

    #[test]
    fn witness_judgement_has_hysteresis() {
        let mut w = WitnessState::default();
        assert_eq!(w.judge(false), Witness::Unconfigured);
        assert_eq!(w.judge(true), Witness::Unknown);
        w.rounds = [Some(true), None];
        assert_eq!(w.judge(true), Witness::Up);
        w.rounds = [Some(false), Some(true)];
        assert_eq!(w.judge(true), Witness::Unknown, "one failed round");
        w.rounds = [Some(false), Some(false)];
        assert_eq!(w.judge(true), Witness::Down);
        w.rounds = [Some(false), None];
        assert_eq!(w.judge(true), Witness::Unknown);
    }

    fn cluster(id: &str, peer: &str, witness: &[&str]) -> Cluster {
        let node = |n: &str| serde_json::json!({ "id": n, "url": "http://127.0.0.1:9" });
        serde_json::from_value(serde_json::json!({
            "id": id,
            "secret": "test-secret-0123456789abcdef-0123",
            "allow_plaintext": true,
            "nodes": [node(id), node(peer)],
            "standby": { "peer": peer, "witness": witness },
        }))
        .unwrap()
    }

    #[test]
    fn the_gate_and_the_watch_follow_the_role() {
        let a = Standby::new(&cluster("a", "b", &[])).unwrap();
        let gate = a.gates().gate("tv/mc");
        let active = a.active();
        assert!(!gate.is_open() && !*active.borrow());
        // The peer answers passive: this node becomes active at once.
        let r = a.on_heartbeat(
            Report {
                id: "b".into(),
                role: Role::Passive,
                priority: 100,
                yielded: false,
                wants_preempt: false,
                incarnation: 1,
                seq: 0,
                settled: true,
            },
            None,
        );
        assert_eq!(r.role, Role::Active);
        assert!(gate.is_open() && *active.borrow());
        assert!(
            a.gates().gate("tv/other").is_open(),
            "a new cell starts open"
        );
        assert_eq!(a.transitions(), 1);
        // Two actives: `a` ranks higher (same priority, lower id) and stays.
        let r = a.on_heartbeat(
            Report {
                id: "b".into(),
                role: Role::Active,
                priority: 100,
                yielded: false,
                wants_preempt: false,
                incarnation: 1,
                seq: 0,
                settled: true,
            },
            None,
        );
        assert_eq!(r.role, Role::Active);
        // A promote while the peer says it is active is refused.
        let still = Report {
            id: "b".into(),
            role: Role::Active,
            priority: 100,
            yielded: false,
            wants_preempt: false,
            incarnation: 1,
            seq: 0,
            settled: true,
        };
        assert!(a.on_promote(still, None).is_err());
        let v = a.view();
        assert_eq!(v.role, StandbyRole::Active);
        assert_eq!(v.peer.role, Some(StandbyRole::Active));
        assert!(v.peer.up);
        assert_eq!(v.witness, "unconfigured");
    }

    #[tokio::test]
    async fn a_demote_closes_the_gate_before_it_answers() {
        let b = Standby::new(&cluster("b", "a", &["tcp://127.0.0.1:9"])).unwrap();
        let gate = b.gates().gate("tv/mc");
        let passive = Report {
            id: "a".into(),
            role: Role::Passive,
            priority: 1,
            yielded: false,
            wants_preempt: false,
            incarnation: 1,
            seq: 0,
            settled: true,
        };
        b.on_heartbeat(passive.clone(), None);
        assert!(gate.is_open());
        let r = b.on_demote(passive.clone(), None).await;
        assert_eq!(r.role, Role::Passive);
        assert!(r.yielded);
        assert!(!gate.is_open());
        assert_eq!(b.view().witnesses.len(), 1);
        assert_eq!(b.view().witness, "unknown");
    }
}
