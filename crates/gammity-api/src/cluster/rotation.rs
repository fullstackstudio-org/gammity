//! Automatic rotation of the cluster key (task 18.6, reworked): nobody types, copies or
//! watches a secret.
//!
//! The *rotator* (the controller; in a cluster without controller candidates, such as a
//! hot-standby pair, the live node with the lowest id) rotates the key on a schedule
//! ([`INTERVAL`] after the last rotation, [`FIRST_AFTER`] after a cluster first runs on its
//! configured secret) and when an administrator asks (`POST /api/v1/cluster/secret/rotate`, on
//! any node: it is forwarded to the rotator). A rotation:
//!
//! 1. **offer**: the rotator generates a new secret (256 random bits), keeps it as the *next*
//!    secret of its key ring ([`super::keyring`]) and offers it to every live node over the
//!    signed cluster transport, sealed with the current cluster key (`POST /cluster/v1/secret`,
//!    `op: offer`). A node keeps it as its next secret: it accepts it, it still signs with the
//!    current one.
//! 2. **switch**: once every live node acknowledged, the rotator signs with the new secret
//!    and orders every node to do the same (`op: switch`). The old secret stays accepted for
//!    [`GRACE`] (one deadline for the whole cluster), or is dropped at once when the
//!    administrator said the old key may have leaked.
//! 3. **grace**: every node drops the old secret by itself at the deadline; no order needed.
//!
//! Every order carries the rotator's controller term and is refused when a newer term is
//! known, like every controller order. Every step is idempotent and keyed by the rotation's
//! epoch (the Unix ms at which the secret was generated). The rotator keeps its progress in
//! `<data_dir>/cluster/key-rotation.json` (no secret in it, only the SHA-256 of the new one);
//! the secret itself is only in the key rings. A controller that takes over mid-rotation finds
//! the offered secret in its own ring and finishes the rotation (it was live, so it was
//! offered the secret before anyone switched).
//!
//! A node that was away (down, or partitioned) when the rotation switched signs with the old
//! secret, which the others still accept during the grace period. It sees a newer key epoch in
//! the status of the nodes it polls and fetches the current secret from one of them
//! (`op: sync`): the answer is sealed with the key that verified the request, so only a holder
//! of the old secret can read it. After the grace period it is refused by every node: its
//! status says it has to join again (with a re-join code, see `pairing::cluster`), and the
//! rotator logs it.
//!
//! A cluster secret taken from an environment variable (`${env:NAME}`) is managed outside
//! gammity: rotating it in gammity's state would silently diverge from the variable (a node
//! set up by hand with the variable would be locked out after the first grace period). Such a
//! cluster is therefore not rotated automatically; its status says so. See docs/cluster.md.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use gammity_config::model::ClusterRole;
use gammity_config::secret::SecretKind;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::keyring::{self, Held, Retiring};
use super::{ClusterService, PREFIX};
use crate::ApiState;
use crate::dto::NodeState;
use crate::pairing::now_ms;
use crate::peer::auth::{CLUSTER, KeySlot, Secrets};
use crate::peer::seal::Sealer;

const DAY_MS: u64 = 24 * 3600 * 1000;

/// How long a key is used before the rotator replaces it: 30 days. Short enough that a copy
/// of the key taken from a node (a backup, a disk image, a former colleague) stops working
/// within a month; long enough that the previous key's [`GRACE`] always ends by itself well
/// before the next rotation, so a rotation never cuts a grace period short.
pub const INTERVAL: Duration = Duration::from_secs(30 * 24 * 3600);
/// When a cluster runs on its configured secret: the first rotation comes after a day. That
/// secret was typed, copied or generated into the config, so it also sits in config history
/// and backups; moving off it early shrinks that exposure, and a day lets an operator finish
/// setting up the cluster first.
pub const FIRST_AFTER: Duration = Duration::from_secs(24 * 3600);
/// How long the previous key stays accepted after a switch: 7 days. A node that is off for a
/// long weekend, a holiday or a hardware repair comes back and catches up by itself; a node
/// away longer joins again with a code (a minute of work). A leaked key is dropped at once
/// instead ("Rotate now" with `revoke_previous`).
pub const GRACE: Duration = Duration::from_secs(7 * 24 * 3600);
/// How often the rotator works through its plan.
pub const TICK: Duration = Duration::from_secs(5);
/// Least time between two attempts to fetch a newer key.
const CATCH_UP_EVERY: Duration = Duration::from_secs(5);
/// What a sealed key is called (associated data of the seal).
const SEAL_KEY: &str = "cluster-key";
/// What a sealed previous key is called.
const SEAL_PREVIOUS: &str = "cluster-key-previous";

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// A duration; with the cargo feature `test-faults` an environment variable (milliseconds)
/// shortens it (integration tests only).
fn tunable(default: Duration, _var: &str) -> u64 {
    #[cfg(feature = "test-faults")]
    if let Some(v) = std::env::var(_var).ok().and_then(|v| v.parse::<u64>().ok()) {
        return v;
    }
    ms(default)
}

fn interval_ms() -> u64 {
    tunable(INTERVAL, "GAMMITY_TEST_KEY_ROTATION_INTERVAL_MS")
}

fn first_after_ms() -> u64 {
    tunable(FIRST_AFTER, "GAMMITY_TEST_KEY_ROTATION_FIRST_MS")
}

fn grace_ms() -> u64 {
    tunable(GRACE, "GAMMITY_TEST_KEY_GRACE_MS")
}

// ---- the wire ---------------------------------------------------------------------------

/// The body of `POST /cluster/v1/secret`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SecretMsg {
    /// Step 1: keep `sealed` (the new secret, sealed with the current cluster key, URL-safe
    /// base64) as the next secret of `epoch`.
    Offer {
        /// The rotator's controller term.
        term: u64,
        /// The rotation's epoch.
        epoch: u64,
        /// The sealed secret.
        sealed: String,
    },
    /// Step 2: sign with the next secret of `epoch` (SHA-256 `hash`); keep the old one until
    /// `until_ms` (absent: drop it at once).
    Switch {
        /// The rotator's controller term.
        term: u64,
        /// The rotation's epoch.
        epoch: u64,
        /// SHA-256 of the secret, hex.
        hash: String,
        /// The end of the grace period.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until_ms: Option<u64>,
    },
    /// A node that was away asks for the current key.
    Sync,
    /// An administrator on another node asked for a rotation now (forwarded to the rotator).
    Request {
        /// Drop the old key at once.
        #[serde(default)]
        revoke: bool,
        /// Who asked.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
}

impl std::fmt::Debug for SecretMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Offer { term, epoch, .. } => write!(f, "Offer(term {term}, epoch {epoch}, ***)"),
            Self::Switch { term, epoch, .. } => write!(f, "Switch(term {term}, epoch {epoch})"),
            Self::Sync => f.write_str("Sync"),
            Self::Request { revoke, .. } => write!(f, "Request(revoke {revoke})"),
        }
    }
}

/// A sealed previous key in a sync answer.
#[derive(Clone, Serialize, Deserialize)]
pub struct SealedPrevious {
    /// The sealed secret.
    pub sealed: String,
    /// Its epoch.
    pub epoch: u64,
    /// The end of its grace period.
    pub until_ms: u64,
}

impl std::fmt::Debug for SealedPrevious {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SealedPrevious(epoch {}, ***)", self.epoch)
    }
}

/// The answer of the control routes of task 18.6 (always `200`, so the reason travels in the
/// signed body).
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct OpAnswer {
    /// Whether the step was taken (or had been taken before).
    pub ok: bool,
    /// Why not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// `sync`: the epoch of the current key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    /// `sync`: the current key, sealed with the key that verified the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed: Option<String>,
    /// `sync`: the previous key during its grace period, sealed the same way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<SealedPrevious>,
}

impl std::fmt::Debug for OpAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpAnswer")
            .field("ok", &self.ok)
            .field("error", &self.error)
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

impl OpAnswer {
    /// The answer of a result.
    #[must_use]
    pub fn of(r: Result<(), String>) -> Self {
        match r {
            Ok(()) => Self {
                ok: true,
                ..Self::default()
            },
            Err(e) => Self {
                ok: false,
                error: Some(e),
                ..Self::default()
            },
        }
    }
}

// ---- the rotator's record and plan (pure) -----------------------------------------------

/// The phase of a rotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// The live nodes are offered the new key.
    Offer,
    /// The live nodes are told to sign with it.
    Switch,
    /// Finished.
    Done,
    /// Given up: the new key was lost (another rotation replaced it).
    Abandoned,
}

impl Phase {
    /// Whether the rotation still has work.
    #[must_use]
    pub fn active(self) -> bool {
        matches!(self, Self::Offer | Self::Switch)
    }
}

/// Why a rotation ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The schedule.
    Scheduled,
    /// An administrator.
    Manual,
    /// Started by an earlier controller, finished by this one.
    Resumed,
}

/// One rotation as the rotator keeps it (no secret).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    /// The epoch of the new key (the Unix ms it was generated).
    pub epoch: u64,
    /// SHA-256 of the new key, hex.
    pub hash: String,
    /// The phase.
    pub phase: Phase,
    /// The term the orders are sent in.
    pub term: u64,
    /// Why.
    pub reason: Reason,
    /// Who asked (a manual rotation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// The old key is dropped at once (it may have leaked).
    #[serde(default)]
    pub revoke: bool,
    /// Unix ms.
    pub started_ms: u64,
    /// Unix ms of the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_ms: Option<u64>,
    /// The end of the grace period of the old key (set at the switch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<u64>,
    /// Nodes that keep the new key.
    #[serde(default)]
    pub acked: BTreeSet<String>,
    /// Nodes that sign with it.
    #[serde(default)]
    pub switched: BTreeSet<String>,
    /// The last error per node that has not confirmed the current phase.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub errors: BTreeMap<String, String>,
    /// Nodes that were away at the end: they catch up by themselves during the grace period.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catching_up: Vec<String>,
}

/// An administrator's request for a rotation now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// Drop the old key at once.
    pub revoke: bool,
    /// Who asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// The content of `key-rotation.json` (on the rotator).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// When this node first acted as rotator on a key of epoch 0 (the first rotation is due
    /// [`FIRST_AFTER`] later).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_seen_ms: Option<u64>,
    /// The last rotation this node ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<Run>,
    /// A rotation asked for and not started yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<Request>,
}

/// What the rotator knows when it plans.
#[derive(Debug, Clone)]
pub struct Facts {
    /// Unix ms.
    pub now_ms: u64,
    /// This node.
    pub own: String,
    /// The controller term (0 in a cluster without candidates).
    pub term: u64,
    /// The epoch of the key this node signs with.
    pub epoch: u64,
    /// The next key of this node's ring: epoch and SHA-256.
    pub next: Option<(u64, String)>,
    /// This node and every other node that answers its polls.
    pub live: BTreeSet<String>,
    /// Why the cluster is not rotated automatically (a secret from an environment variable).
    pub env: Option<String>,
    /// A live node uses a newer key than this one (this node catches up first).
    pub behind: bool,
    /// The end of the grace period of the previous key of this node's ring.
    pub previous_until_ms: Option<u64>,
    /// [`INTERVAL`].
    pub interval_ms: u64,
    /// [`FIRST_AFTER`].
    pub first_after_ms: u64,
}

/// What the rotator does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Nothing now; the reason, when something holds rotation back.
    Wait(Option<String>),
    /// Generate a new key and offer it.
    Start {
        /// Why.
        reason: Reason,
        /// Who asked.
        by: Option<String>,
        /// Drop the old key at once.
        revoke: bool,
    },
    /// Offer the next key to these nodes.
    Offer(Vec<String>),
    /// Every live node keeps the key: switch here.
    SwitchSelf,
    /// Tell these nodes to switch.
    Switch(Vec<String>),
    /// Every live node switched.
    Finish,
}

/// When the next scheduled rotation is due on a rotator with `record` and key epoch `epoch`.
#[must_use]
pub fn due_at(
    record: &Record,
    epoch: u64,
    now_ms: u64,
    interval_ms: u64,
    first_after_ms: u64,
) -> u64 {
    if epoch > 0 {
        epoch.saturating_add(interval_ms)
    } else {
        record
            .first_seen_ms
            .unwrap_or(now_ms)
            .saturating_add(first_after_ms)
    }
}

/// The rotator's next step (pure). It also reconciles `record` with the key ring: a rotation
/// whose next key this node holds is finished here (begun before a restart, or by an earlier
/// controller), one this node switched to already goes on with the switch, and one whose key
/// was lost is given up.
pub fn plan(record: &mut Record, f: &Facts) -> Plan {
    if f.epoch == 0 {
        record.first_seen_ms.get_or_insert(f.now_ms);
    } else {
        // An override later starts on a configured secret again: a day from then.
        record.first_seen_ms = None;
    }
    let active = record.last.as_ref().filter(|r| r.phase.active()).cloned();
    match (&f.next, active) {
        (Some((epoch, hash)), active) if active.as_ref().is_none_or(|r| r.epoch != *epoch) => {
            // A next key without a run for it: offered by an earlier controller, or a run of
            // this node lost with its record. Finish it (an older run of ours is replaced:
            // its key was superseded).
            record.last = Some(Run {
                epoch: *epoch,
                hash: hash.clone(),
                phase: Phase::Offer,
                term: f.term,
                reason: Reason::Resumed,
                by: None,
                revoke: false,
                started_ms: f.now_ms,
                finished_ms: None,
                until_ms: None,
                acked: BTreeSet::from([f.own.clone()]),
                switched: BTreeSet::new(),
                errors: BTreeMap::new(),
                catching_up: Vec::new(),
            });
        }
        (None, Some(run)) => {
            if let Some(last) = record.last.as_mut() {
                if f.epoch == run.epoch {
                    // Switched here already (before a restart): the others follow, with the
                    // deadline this node's ring keeps for the old key.
                    if last.phase == Phase::Offer {
                        last.phase = Phase::Switch;
                        last.until_ms = f.previous_until_ms;
                        last.revoke = f.previous_until_ms.is_none();
                    }
                    last.switched.insert(f.own.clone());
                } else {
                    last.phase = Phase::Abandoned;
                    last.finished_ms = Some(f.now_ms);
                }
            }
        }
        _ => {}
    }
    if let Some(run) = record.last.as_mut().filter(|r| r.phase.active()) {
        run.term = f.term;
        // Errors of nodes that are not live any more do not hold anything up.
        run.errors.retain(|id, _| f.live.contains(id));
        return match run.phase {
            Phase::Offer => {
                let waiting: Vec<String> = f.live.difference(&run.acked).cloned().collect();
                if waiting.is_empty() {
                    Plan::SwitchSelf
                } else {
                    Plan::Offer(waiting)
                }
            }
            _ => {
                let waiting: Vec<String> = f.live.difference(&run.switched).cloned().collect();
                if waiting.is_empty() {
                    Plan::Finish
                } else {
                    Plan::Switch(waiting)
                }
            }
        };
    }
    if let Some(why) = &f.env {
        return Plan::Wait(Some(why.clone()));
    }
    if f.behind {
        return Plan::Wait(Some(
            "this node fetches the newer key of another node first".to_owned(),
        ));
    }
    if let Some(req) = &record.pending {
        return Plan::Start {
            reason: Reason::Manual,
            by: req.by.clone(),
            revoke: req.revoke,
        };
    }
    if f.now_ms >= due_at(record, f.epoch, f.now_ms, f.interval_ms, f.first_after_ms) {
        return Plan::Start {
            reason: Reason::Scheduled,
            by: None,
            revoke: false,
        };
    }
    Plan::Wait(None)
}

/// The epoch of a new key generated at `now_ms`: always above every epoch this node knows.
#[must_use]
pub fn new_epoch(now_ms: u64, epoch: u64, next: Option<u64>) -> u64 {
    now_ms
        .max(epoch.saturating_add(1))
        .max(next.map_or(0, |n| n.saturating_add(1)))
}

// ---- what the API shows -----------------------------------------------------------------

/// A rotation as `GET /api/v1/cluster/secret/rotation` shows it.
#[derive(Debug, Clone, Serialize)]
pub struct RunView {
    /// `offer`, `switch`, `done` or `abandoned`.
    pub phase: Phase,
    /// `scheduled`, `manual` or `resumed`.
    pub reason: Reason,
    /// Who asked.
    pub by: Option<String>,
    /// The old key was dropped at once.
    pub revoke: bool,
    /// Unix ms.
    pub started_ms: u64,
    /// Unix ms.
    pub finished_ms: Option<u64>,
    /// Live nodes the current phase waits for, with the last error.
    pub waiting: BTreeMap<String, Option<String>>,
    /// Nodes that were away: they catch up during the grace period.
    pub catching_up: Vec<String>,
}

/// What `GET /api/v1/cluster/secret/rotation` answers.
#[derive(Debug, Clone, Serialize)]
pub struct KeyView {
    /// The key is rotated automatically.
    pub automatic: bool,
    /// Why not, or why it is held back now.
    pub paused: Option<String>,
    /// The key comes from an environment variable on this node.
    pub env: bool,
    /// The epoch of the key this node signs with (0: the configured `cluster.secret`).
    pub epoch: u64,
    /// Unix ms of the last rotation (the key's epoch), absent before the first.
    pub last_rotation_ms: Option<u64>,
    /// Unix ms when the next scheduled rotation is due (absent when unknown here).
    pub next_rotation_ms: Option<u64>,
    /// Until when this node still accepts the previous key.
    pub previous_until_ms: Option<u64>,
    /// A rotation is under way.
    pub rotating: bool,
    /// The last rotation this node ran as rotator.
    pub rotation: Option<RunView>,
    /// The node that rotates (the controller).
    pub rotator: Option<String>,
    /// This node is it.
    pub is_rotator: bool,
    /// Days between rotations.
    pub interval_days: u64,
    /// Days the old key stays accepted.
    pub grace_days: u64,
    /// Other nodes that refuse this node's key or whose key this node refuses: away longer
    /// than the grace period (or set up with another secret). They join again with a code.
    pub needs_rejoin: Vec<String>,
    /// Every other node refuses this node: it has to join again.
    pub locked_out: bool,
    /// "Rotate now" is possible (the API forwards it to the rotator).
    pub can_rotate: bool,
    /// This node's cluster address (what a re-join sends as its `url`).
    pub own_url: Option<String>,
}

// ---- the rotation service ---------------------------------------------------------------

/// The rotation state of this node: its record as rotator, and the catch-up of a node that
/// was away.
#[derive(Debug)]
pub struct Rotation {
    path: PathBuf,
    record: Mutex<Record>,
    wake: tokio::sync::Notify,
    /// Why rotation is held back now (for the view).
    paused: Mutex<Option<String>>,
    /// The last attempt to fetch a newer key.
    last_sync: Mutex<Option<Instant>>,
    /// Nodes logged as locked out, per key epoch (logged once).
    logged: Mutex<HashSet<(String, u64)>>,
}

/// The nodes this node can talk to right now.
fn is_live(state: NodeState) -> bool {
    matches!(
        state,
        NodeState::Up | NodeState::Suspect | NodeState::Draining
    )
}

impl Rotation {
    /// The record kept in `data_dir/cluster/key-rotation.json`.
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        let path = data_dir.join("cluster").join("key-rotation.json");
        let record = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path,
            record: Mutex::new(record),
            wake: tokio::sync::Notify::new(),
            paused: Mutex::new(None),
            last_sync: Mutex::new(None),
            logged: Mutex::new(HashSet::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Record> {
        self.record.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn persist(&self, record: &Record) {
        let write = || -> std::io::Result<()> {
            crate::pairing::store::write_private(
                &self.path,
                &serde_json::to_vec_pretty(record).map_err(std::io::Error::other)?,
            )
        };
        if let Err(e) = write() {
            tracing::warn!(file = %self.path.display(), "cannot keep the state of the cluster key rotation: {e}");
        }
    }

    /// Changes the record and writes it when it changed.
    fn edit<T>(&self, f: impl FnOnce(&mut Record) -> T) -> T {
        let mut guard = self.lock();
        let before = guard.clone();
        let out = f(&mut guard);
        if *guard != before {
            let copy = guard.clone();
            drop(guard);
            self.persist(&copy);
        }
        out
    }

    /// The record now.
    #[must_use]
    pub fn record(&self) -> Record {
        self.lock().clone()
    }

    /// What the API shows.
    #[must_use]
    pub fn view(&self, service: &ClusterService) -> KeyView {
        let cluster = service.current();
        let env = !matches!(cluster.secret.kind(), SecretKind::Literal);
        let ring = service.ring();
        let epoch = service.key_epoch();
        let record = self.record();
        let rotator = rotator_id(service);
        let is_rotator = rotator_term(service).is_some();
        let (needs_rejoin, locked_out, env_peer) = service.with_view(|v| {
            let others: Vec<_> = cluster
                .nodes
                .iter()
                .filter(|n| n.id != cluster.id)
                .collect();
            let refused: Vec<String> = others
                .iter()
                .filter(|n| {
                    v.peer(&n.id)
                        .is_some_and(|p| p.state == NodeState::Unauthorized)
                })
                .map(|n| n.id.clone())
                .collect();
            let locked = !others.is_empty() && refused.len() == others.len();
            let env_peer = others.iter().find_map(|n| {
                v.peer(&n.id)
                    .and_then(|p| p.status.as_ref())
                    .filter(|s| s.key_env)
                    .map(|_| n.id.clone())
            });
            (refused, locked, env_peer)
        });
        let paused = env_reason(env, env_peer.as_deref()).or_else(|| {
            self.paused
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        });
        let run = record.last.as_ref();
        let rotation = run.map(|r| {
            let waiting = if r.phase.active() {
                let done = if r.phase == Phase::Offer {
                    &r.acked
                } else {
                    &r.switched
                };
                service.with_view(|v| {
                    cluster
                        .nodes
                        .iter()
                        .filter(|n| {
                            n.id != cluster.id
                                && !done.contains(&n.id)
                                && v.peer(&n.id).is_some_and(|p| is_live(p.state))
                        })
                        .map(|n| (n.id.clone(), r.errors.get(&n.id).cloned()))
                        .collect()
                })
            } else {
                BTreeMap::new()
            };
            RunView {
                phase: r.phase,
                reason: r.reason,
                by: r.by.clone(),
                revoke: r.revoke,
                started_ms: r.started_ms,
                finished_ms: r.finished_ms,
                waiting,
                catching_up: r.catching_up.clone(),
            }
        });
        let next_rotation_ms = if env {
            None
        } else if epoch > 0 {
            Some(epoch.saturating_add(interval_ms()))
        } else if is_rotator {
            Some(due_at(
                &record,
                0,
                now_ms(),
                interval_ms(),
                first_after_ms(),
            ))
        } else {
            None
        };
        let rotating = ring.as_ref().is_some_and(|r| r.next.is_some())
            || run.is_some_and(|r| r.phase.active());
        KeyView {
            automatic: !env && env_peer.is_none(),
            paused,
            env,
            epoch,
            last_rotation_ms: (epoch > 0).then_some(epoch),
            next_rotation_ms,
            previous_until_ms: ring
                .as_ref()
                .and_then(|r| r.previous.as_ref())
                .map(|p| p.until_ms)
                .filter(|u| *u > now_ms()),
            rotating,
            rotation,
            rotator,
            is_rotator,
            interval_days: interval_ms() / DAY_MS,
            grace_days: grace_ms() / DAY_MS,
            needs_rejoin,
            locked_out,
            can_rotate: !env && env_peer.is_none() && !rotating,
            own_url: cluster.own().map(|n| n.url.clone()),
        }
    }

    /// An administrator asks for a rotation now: kept for the rotator, or forwarded to it.
    pub async fn request(
        &self,
        service: &ClusterService,
        revoke: bool,
        by: Option<String>,
    ) -> Result<(), String> {
        let cluster = service.current();
        if !matches!(cluster.secret.kind(), SecretKind::Literal) {
            return Err(env_reason(true, None).unwrap_or_default());
        }
        if rotator_term(service).is_some() {
            return self.accept_request(service, revoke, by);
        }
        let to = rotator_id(service).ok_or(
            "no controller is elected right now: try again in a moment (the controller rotates the key)",
        )?;
        let msg = SecretMsg::Request { revoke, by };
        let answer = send(service, &to, &msg).await?;
        if answer.ok {
            Ok(())
        } else {
            Err(answer.error.unwrap_or_else(|| "refused".to_owned()))
        }
    }

    fn accept_request(
        &self,
        service: &ClusterService,
        revoke: bool,
        by: Option<String>,
    ) -> Result<(), String> {
        if service.ring().is_some_and(|r| r.next.is_some()) {
            return Err("a rotation of the cluster key is under way".to_owned());
        }
        let result = self.edit(|r| {
            if r.last.as_ref().is_some_and(|l| l.phase.active()) {
                return Err("a rotation of the cluster key is under way".to_owned());
            }
            r.pending = Some(Request { revoke, by });
            Ok(())
        });
        if result.is_ok() {
            self.wake.notify_one();
        }
        result
    }

    /// The rotator's loop: works through its plan every [`TICK`] (and at once after a
    /// request or a step).
    pub async fn run(&self, api: ApiState, service: ClusterService, cancel: CancellationToken) {
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.wake.notified() => {}
                () = tokio::time::sleep(TICK) => {}
            }
            if self.tick(&api, &service).await {
                // A step was taken: the next one at once.
                self.wake.notify_one();
            }
        }
    }

    /// One step of the rotator; `true` when it moved on.
    async fn tick(&self, api: &ApiState, service: &ClusterService) -> bool {
        let Some(term) = rotator_term(service) else {
            *self.paused.lock().unwrap_or_else(PoisonError::into_inner) = None;
            return false;
        };
        let cluster = service.current();
        let own = service.id().to_owned();
        let env = !matches!(cluster.secret.kind(), SecretKind::Literal);
        let ring = service.ring();
        let epoch = service.key_epoch();
        let next = ring
            .as_ref()
            .and_then(|r| r.next.as_ref())
            .map(|n| (n.epoch, keyring::hash(&n.secret)));
        let (live, behind, env_peer, refused) = service.with_view(|v| {
            let mut live = BTreeSet::from([own.clone()]);
            let mut behind = false;
            let mut env_peer = None;
            let mut refused = Vec::new();
            for n in cluster.nodes.iter().filter(|n| n.id != own) {
                let Some(p) = v.peer(&n.id) else { continue };
                if p.state == NodeState::Unauthorized {
                    refused.push(n.id.clone());
                }
                if let Some(s) = &p.status {
                    if s.key_env && env_peer.is_none() {
                        env_peer = Some(n.id.clone());
                    }
                    if is_live(p.state) && s.key_epoch > epoch {
                        behind = true;
                    }
                }
                if is_live(p.state) {
                    live.insert(n.id.clone());
                }
            }
            (live, behind, env_peer, refused)
        });
        self.log_refused(&refused, epoch);
        let facts = Facts {
            now_ms: now_ms(),
            own: own.clone(),
            term,
            epoch,
            next,
            live,
            env: env_reason(env, env_peer.as_deref()),
            behind,
            previous_until_ms: ring
                .as_ref()
                .and_then(|r| r.previous.as_ref())
                .map(|p| p.until_ms),
            interval_ms: interval_ms(),
            first_after_ms: first_after_ms(),
        };
        let step = self.edit(|r| plan(r, &facts));
        *self.paused.lock().unwrap_or_else(PoisonError::into_inner) = match &step {
            Plan::Wait(why) => why.clone(),
            _ => None,
        };
        match step {
            Plan::Wait(_) => false,
            Plan::Start { reason, by, revoke } => {
                self.start(api, service, &facts, reason, by, revoke)
            }
            Plan::Offer(nodes) => self.offer(service, &facts, nodes).await,
            Plan::SwitchSelf => self.switch_self(service, &facts),
            Plan::Switch(nodes) => self.switch(service, nodes).await,
            Plan::Finish => {
                self.finish(api, service, &facts);
                false
            }
        }
    }

    /// Generates the new key, keeps it as this node's next key and records the rotation.
    fn start(
        &self,
        api: &ApiState,
        service: &ClusterService,
        f: &Facts,
        reason: Reason,
        by: Option<String>,
        revoke: bool,
    ) -> bool {
        let Some(secret) = crate::secrets::generate() else {
            tracing::error!("cluster key rotation: no random bytes available");
            return false;
        };
        let epoch = new_epoch(f.now_ms, f.epoch, f.next.as_ref().map(|n| n.0));
        let Ok(config_secret) = service.config_secret() else {
            return false;
        };
        if let Err(e) = service
            .keyring()
            .update(&config_secret, |r| r.offer(epoch, &secret))
        {
            tracing::error!("cluster key rotation cannot start: {e}");
            return false;
        }
        service.reload_keys();
        let detail =
            json!({ "epoch": epoch, "reason": reason, "by": by, "revoke_previous": revoke });
        let run = Run {
            epoch,
            hash: keyring::hash(&secret),
            phase: Phase::Offer,
            term: f.term,
            reason,
            by,
            revoke,
            started_ms: f.now_ms,
            finished_ms: None,
            until_ms: None,
            acked: BTreeSet::from([f.own.clone()]),
            switched: BTreeSet::new(),
            errors: BTreeMap::new(),
            catching_up: Vec::new(),
        };
        self.edit(|r| {
            r.last = Some(run);
            r.pending = None;
        });
        tracing::info!(epoch, reason = ?reason, revoke, "cluster key rotation started");
        api.audit()
            .event("cluster.key_rotation_started", None, detail, false, None);
        true
    }

    async fn offer(&self, service: &ClusterService, f: &Facts, nodes: Vec<String>) -> bool {
        let Some(next) = service.ring().and_then(|r| r.next) else {
            return false;
        };
        let sealed = match service
            .sealer()
            .seal(next.secret.as_bytes(), SEAL_KEY, next.epoch)
        {
            Ok(s) => crate::secrets::base64url(&s),
            Err(e) => {
                tracing::error!("cluster key rotation: cannot seal the new key: {e}");
                return false;
            }
        };
        let msg = SecretMsg::Offer {
            term: f.term,
            epoch: next.epoch,
            sealed,
        };
        let results = send_all(service, &nodes, &msg).await;
        self.record_results(next.epoch, results, |r, id| {
            r.acked.insert(id);
        })
    }

    fn switch_self(&self, service: &ClusterService, f: &Facts) -> bool {
        let Some(run) = self.record().last.filter(|r| r.phase == Phase::Offer) else {
            return false;
        };
        let until = (!run.revoke).then(|| f.now_ms.saturating_add(grace_ms()));
        let Ok(config_secret) = service.config_secret() else {
            return false;
        };
        if let Err(e) = service
            .keyring()
            .update(&config_secret, |r| r.switch(run.epoch, &run.hash, until))
        {
            tracing::error!("cluster key rotation cannot switch here: {e}");
            return false;
        }
        service.reload_keys();
        tracing::info!(
            epoch = run.epoch,
            "every live node keeps the new cluster key: switching"
        );
        self.edit(|r| {
            if let Some(last) = r.last.as_mut().filter(|l| l.epoch == run.epoch) {
                last.phase = Phase::Switch;
                last.until_ms = until;
                last.switched.insert(f.own.clone());
                last.errors.clear();
            }
        });
        true
    }

    async fn switch(&self, service: &ClusterService, nodes: Vec<String>) -> bool {
        let Some(run) = self.record().last.filter(|r| r.phase == Phase::Switch) else {
            return false;
        };
        let msg = SecretMsg::Switch {
            term: run.term,
            epoch: run.epoch,
            hash: run.hash.clone(),
            until_ms: run.until_ms,
        };
        let results = send_all(service, &nodes, &msg).await;
        self.record_results(run.epoch, results, |r, id| {
            r.switched.insert(id);
        })
    }

    /// Notes the answers of a phase; `true` when a node confirmed.
    fn record_results(
        &self,
        epoch: u64,
        results: Vec<(String, Result<(), String>)>,
        mut done: impl FnMut(&mut Run, String),
    ) -> bool {
        self.edit(|r| {
            let Some(run) = r.last.as_mut().filter(|l| l.epoch == epoch) else {
                return false;
            };
            let mut moved = false;
            for (id, result) in results {
                match result {
                    Ok(()) => {
                        run.errors.remove(&id);
                        done(run, id);
                        moved = true;
                    }
                    Err(e) => {
                        if run.errors.get(&id) != Some(&e) {
                            tracing::info!(node = %id, phase = ?run.phase, "cluster key rotation: node has not confirmed yet: {e}");
                        }
                        run.errors.insert(id, e);
                    }
                }
            }
            moved
        })
    }

    fn finish(&self, api: &ApiState, service: &ClusterService, f: &Facts) {
        let cluster = service.current();
        let finished = self.edit(|r| {
            let run = r.last.as_mut().filter(|l| l.phase == Phase::Switch)?;
            run.phase = Phase::Done;
            run.finished_ms = Some(f.now_ms);
            run.catching_up = cluster
                .nodes
                .iter()
                .filter(|n| !run.switched.contains(&n.id))
                .map(|n| n.id.clone())
                .collect();
            Some(run.clone())
        });
        if let Some(run) = finished {
            tracing::info!(
                epoch = run.epoch,
                catching_up = ?run.catching_up,
                "cluster key rotation done"
            );
            api.audit().event(
                "cluster.key_rotation_done",
                None,
                json!({ "epoch": run.epoch, "catching_up": run.catching_up, "revoke_previous": run.revoke }),
                false,
                None,
            );
        }
    }

    fn log_refused(&self, refused: &[String], epoch: u64) {
        let mut logged = self.logged.lock().unwrap_or_else(PoisonError::into_inner);
        for id in refused {
            if logged.insert((id.clone(), epoch)) {
                tracing::warn!(
                    node = %id,
                    "node {id} does not accept the current cluster key (it was away longer than the grace period, or has another secret): it needs to join again with a re-join code"
                );
            }
        }
    }

    /// Every node, once per heartbeat: drops the previous key at the end of its grace period
    /// and fetches a newer key from a node that has one.
    pub async fn follow(&self, service: &ClusterService) {
        if let (Some(ring), Ok(config_secret)) = (service.ring(), service.config_secret())
            && ring
                .previous
                .as_ref()
                .is_some_and(|p| p.until_ms <= now_ms())
        {
            match service
                .keyring()
                .update(&config_secret, |r| Ok(r.expire(now_ms())))
            {
                Ok(true) => {
                    tracing::info!(
                        "the grace period of the previous cluster key is over: it is not accepted any more"
                    );
                    service.reload_keys();
                }
                Ok(false) => {}
                Err(e) => tracing::warn!("{e}"),
            }
        }
        let epoch = service.key_epoch();
        let cluster = service.current();
        let newer = service.with_view(|v| {
            cluster
                .nodes
                .iter()
                .filter(|n| n.id != cluster.id)
                .filter_map(|n| {
                    let p = v.peer(&n.id)?;
                    let e = p.status.as_ref()?.key_epoch;
                    (is_live(p.state) && e > epoch).then(|| (e, n.id.clone()))
                })
                .max()
        });
        let Some((_, from)) = newer else {
            return;
        };
        {
            let mut last = self
                .last_sync
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if last.is_some_and(|t| t.elapsed() < CATCH_UP_EVERY) {
                return;
            }
            *last = Some(Instant::now());
        }
        if !matches!(cluster.secret.kind(), SecretKind::Literal) {
            tracing::warn!(node = %from, "another node uses a newer cluster key, but this node takes its secret from an environment variable: it is not changed here (set the same secret in the variable on every node)");
            return;
        }
        match catch_up(service, &from).await {
            Ok(e) => {
                tracing::info!(node = %from, epoch = e, "fetched the current cluster key from another node")
            }
            Err(e) => tracing::info!(node = %from, "cannot fetch the current cluster key yet: {e}"),
        }
    }
}

/// Why the cluster is not rotated automatically, for a secret from an environment variable
/// here (`own`) or on node `peer`.
fn env_reason(own: bool, peer: Option<&str>) -> Option<String> {
    if own {
        return Some("the cluster secret comes from an environment variable on this node: it is managed there, so gammity does not rotate it (rotate it in the variable on every node)".to_owned());
    }
    peer.map(|p| format!("node {p} takes the cluster secret from an environment variable: it is managed there, so gammity does not rotate it (rotate it in the variable on every node)"))
}

/// The term this node rotates in, when it is the rotator: the controller (its term), or in a
/// cluster without controller candidates the live node with the lowest id (term 0).
#[must_use]
pub fn rotator_term(service: &ClusterService) -> Option<u64> {
    let cluster = service.current();
    if cluster
        .nodes
        .iter()
        .any(|n| n.has_role(ClusterRole::Controller))
    {
        return service.controller().controller_term();
    }
    (lowest_live(service).as_deref() == Some(service.id())).then_some(0)
}

/// The rotator as this node sees it.
#[must_use]
pub fn rotator_id(service: &ClusterService) -> Option<String> {
    let cluster = service.current();
    if cluster
        .nodes
        .iter()
        .any(|n| n.has_role(ClusterRole::Controller))
    {
        return service.controller().info().id;
    }
    lowest_live(service)
}

fn lowest_live(service: &ClusterService) -> Option<String> {
    let cluster = service.current();
    service.with_view(|v| {
        cluster
            .nodes
            .iter()
            .filter(|n| n.id == cluster.id || v.peer(&n.id).is_some_and(|p| is_live(p.state)))
            .map(|n| n.id.clone())
            .min()
    })
}

async fn send(service: &ClusterService, to: &str, msg: &SecretMsg) -> Result<OpAnswer, String> {
    let cluster = service.current();
    let url = cluster
        .node(to)
        .map(|n| n.url.clone())
        .ok_or("not in the cluster")?;
    let path = format!("{PREFIX}/secret");
    let call = service.call(to, &url, &path, 8192, Duration::from_secs(5));
    let (answer, _) = service
        .client()
        .post_json::<SecretMsg, OpAnswer>(&call, msg)
        .await
        .map_err(|e| super::describe_fetch(&e))?;
    Ok(answer)
}

async fn send_all(
    service: &ClusterService,
    nodes: &[String],
    msg: &SecretMsg,
) -> Vec<(String, Result<(), String>)> {
    let own = service.id();
    futures_util::future::join_all(nodes.iter().filter(|id| *id != own).map(|id| async move {
        let r = match send(service, id, msg).await {
            Ok(a) if a.ok => Ok(()),
            Ok(a) => Err(a.error.unwrap_or_else(|| "refused".to_owned())),
            Err(e) => Err(e),
        };
        (id.clone(), r)
    }))
    .await
}

/// Fetches the current key from node `from` and installs it here. Returns its epoch.
async fn catch_up(service: &ClusterService, from: &str) -> Result<u64, String> {
    let answer = send(service, from, &SecretMsg::Sync).await?;
    if !answer.ok {
        return Err(answer.error.unwrap_or_else(|| "refused".to_owned()));
    }
    let (Some(epoch), Some(sealed)) = (answer.epoch, answer.sealed.as_deref()) else {
        return Err("the answer holds no key".to_owned());
    };
    if epoch <= service.key_epoch() {
        return Ok(epoch);
    }
    let sealer = service.sealer();
    let open = |sealed: &str, kind: &str, generation: u64| -> Result<Zeroizing<String>, String> {
        let bytes = crate::secrets::base64url_decode(sealed).ok_or("malformed sealed key")?;
        let plain = sealer
            .open(&bytes, kind, generation)
            .map_err(|e| e.to_string())?;
        String::from_utf8(plain)
            .map(Zeroizing::new)
            .map_err(|_| "malformed sealed key".to_owned())
    };
    let current = Held {
        secret: open(sealed, SEAL_KEY, epoch)?,
        epoch,
    };
    let previous = match &answer.previous {
        Some(p) => Some(Retiring {
            secret: open(&p.sealed, SEAL_PREVIOUS, p.epoch)?,
            epoch: p.epoch,
            until_ms: p.until_ms,
        }),
        None => None,
    };
    let config_secret = service.config_secret()?;
    service
        .keyring()
        .update(&config_secret, |r| r.install(current, previous))?;
    service.reload_keys();
    Ok(epoch)
}

/// `POST /cluster/v1/secret` from node `from`, verified with this node's key `slot`.
pub(crate) async fn serve(
    service: &ClusterService,
    from: &str,
    slot: Option<KeySlot>,
    msg: SecretMsg,
) -> OpAnswer {
    tracing::debug!(from, msg = ?msg, "cluster key message");
    // Orders are only taken from a node that holds the key in use (or, for a switch, the
    // key it switches to): a holder of the previous key alone, during its grace period, can
    // fetch the current key (sync) but never plant a key of its own.
    let refuse = |what: &str| {
        OpAnswer::of(Err(format!(
            "{what} must be signed with the cluster key in use"
        )))
    };
    match msg {
        SecretMsg::Sync => serve_sync(service, slot),
        // A repeat of an offer this node already switched to (a controller that took over
        // mid-rotation offers again, signed with the key this node now keeps as previous):
        // nothing to take, so nothing can be planted.
        SecretMsg::Offer { epoch, .. }
            if slot.is_some_and(|s| s != KeySlot::Current) && service.key_epoch() == epoch =>
        {
            OpAnswer::of(Ok(()))
        }
        SecretMsg::Request { .. } | SecretMsg::Offer { .. }
            if slot.is_some_and(|s| s != KeySlot::Current) =>
        {
            refuse("an offer or a rotation request")
        }
        SecretMsg::Switch { epoch, .. }
            if match slot {
                Some(KeySlot::Next) | None => false,
                // Only a repeat: this node signs with that key already.
                Some(KeySlot::Current) => service.key_epoch() != epoch,
                Some(KeySlot::Previous) => true,
            } =>
        {
            refuse("a switch")
        }
        SecretMsg::Request { revoke, by } => {
            if rotator_term(service).is_none() {
                return OpAnswer::of(Err(
                    "this node does not rotate the cluster key (it is not the controller)"
                        .to_owned(),
                ));
            }
            let by = Some(match by {
                Some(b) => format!("{b} (via {from})"),
                None => format!("node {from}"),
            });
            OpAnswer::of(service.rotation().accept_request(service, revoke, by))
        }
        SecretMsg::Offer {
            term,
            epoch,
            sealed,
        } => OpAnswer::of(take_offer(service, term, epoch, &sealed)),
        SecretMsg::Switch {
            term,
            epoch,
            hash,
            until_ms,
        } => OpAnswer::of(take_switch(service, term, epoch, &hash, until_ms)),
    }
}

fn check_order(service: &ClusterService, term: u64) -> Result<(), String> {
    if !matches!(service.current().secret.kind(), SecretKind::Literal) {
        return Err(env_reason(true, None).unwrap_or_default());
    }
    service
        .controller()
        .check_term(term)
        .map_err(|_| "a newer controller term is known here: the order is stale".to_owned())
}

fn take_offer(service: &ClusterService, term: u64, epoch: u64, sealed: &str) -> Result<(), String> {
    check_order(service, term)?;
    let bytes = crate::secrets::base64url_decode(sealed).ok_or("malformed sealed key")?;
    // Opened with the key in use only (not a previous or next one).
    let effective = service.effective()?;
    let sealer = Sealer::new(
        CLUSTER,
        Secrets {
            current: effective.current.as_bytes(),
            previous: None,
            next: None,
        },
    )
    .map_err(|e| e.to_string())?;
    let plain = Zeroizing::new(
        sealer
            .open(&bytes, SEAL_KEY, epoch)
            .map_err(|e| e.to_string())?,
    );
    let secret = std::str::from_utf8(&plain).map_err(|_| "malformed sealed key")?;
    let config_secret = service.config_secret()?;
    if service
        .keyring()
        .update(&config_secret, |r| r.offer(epoch, secret))?
    {
        service.reload_keys();
    }
    Ok(())
}

fn take_switch(
    service: &ClusterService,
    term: u64,
    epoch: u64,
    hash: &str,
    until_ms: Option<u64>,
) -> Result<(), String> {
    check_order(service, term)?;
    let config_secret = service.config_secret()?;
    if service
        .keyring()
        .update(&config_secret, |r| r.switch(epoch, hash, until_ms))?
    {
        service.reload_keys();
        tracing::info!(epoch, "this node signs with the new cluster key");
    }
    Ok(())
}

/// The current key, sealed with the key of `slot` (the one the asking node signs with), and
/// the previous key during its grace period.
fn serve_sync(service: &ClusterService, slot: Option<KeySlot>) -> OpAnswer {
    let Ok(effective) = service.effective() else {
        return OpAnswer::of(Err("the cluster key cannot be read here".to_owned()));
    };
    let ring = service.ring();
    let key: &str = match slot {
        Some(KeySlot::Current) | None => &effective.current,
        Some(KeySlot::Previous) => match effective.previous.as_deref() {
            Some(p) => p,
            None => {
                return OpAnswer::of(Err("the previous key is not accepted any more".to_owned()));
            }
        },
        Some(KeySlot::Next) => {
            return OpAnswer::of(Err(
                "this node does not use a newer key than yours".to_owned()
            ));
        }
    };
    let sealer = match Sealer::new(
        CLUSTER,
        Secrets {
            current: key.as_bytes(),
            previous: None,
            next: None,
        },
    ) {
        Ok(s) => s,
        Err(e) => return OpAnswer::of(Err(e.to_string())),
    };
    let seal = |secret: &str, kind: &str, generation: u64| {
        sealer
            .seal(secret.as_bytes(), kind, generation)
            .map(|b| crate::secrets::base64url(&b))
            .map_err(|e| e.to_string())
    };
    let sealed = match seal(&effective.current, SEAL_KEY, effective.epoch) {
        Ok(s) => s,
        Err(e) => return OpAnswer::of(Err(e)),
    };
    let previous = ring
        .as_ref()
        .and_then(|r| r.previous.as_ref())
        .filter(|p| p.until_ms > now_ms())
        .and_then(|p| {
            seal(&p.secret, SEAL_PREVIOUS, p.epoch)
                .ok()
                .map(|sealed| SealedPrevious {
                    sealed,
                    epoch: p.epoch,
                    until_ms: p.until_ms,
                })
        });
    OpAnswer {
        ok: true,
        epoch: Some(effective.epoch),
        sealed: Some(sealed),
        previous,
        ..OpAnswer::default()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const DAY: u64 = DAY_MS;

    fn facts(now: u64, epoch: u64, next: Option<(u64, &str)>, live: &[&str]) -> Facts {
        Facts {
            now_ms: now,
            own: "a".to_owned(),
            term: 3,
            epoch,
            next: next.map(|(e, h)| (e, h.to_owned())),
            live: live.iter().map(|s| (*s).to_owned()).collect(),
            env: None,
            behind: false,
            previous_until_ms: None,
            interval_ms: 30 * DAY,
            first_after_ms: DAY,
        }
    }

    /// Runs the rotator's plan against simulated node rings: the pure state machine end to
    /// end, with nodes that answer or not.
    struct Sim {
        record: Record,
        /// Per node: (epoch, next epoch).
        rings: BTreeMap<String, (u64, Option<u64>)>,
    }

    impl Sim {
        fn new(nodes: &[&str]) -> Self {
            Self {
                record: Record::default(),
                rings: nodes.iter().map(|n| ((*n).to_owned(), (0, None))).collect(),
            }
        }

        /// One tick on rotator `own` with `live` answering; returns the plan.
        fn tick(&mut self, own: &str, now: u64, live: &[&str]) -> Plan {
            let (epoch, next) = self.rings[own];
            let mut f = facts(now, epoch, next.map(|e| (e, "h")), live);
            f.own = own.to_owned();
            let p = plan(&mut self.record, &f);
            match &p {
                Plan::Start { revoke, .. } => {
                    let e = new_epoch(now, epoch, next);
                    self.rings.get_mut(own).unwrap().1 = Some(e);
                    self.record.last = Some(Run {
                        epoch: e,
                        hash: "h".to_owned(),
                        phase: Phase::Offer,
                        term: 3,
                        reason: Reason::Scheduled,
                        by: None,
                        revoke: *revoke,
                        started_ms: now,
                        finished_ms: None,
                        until_ms: None,
                        acked: BTreeSet::from([own.to_owned()]),
                        switched: BTreeSet::new(),
                        errors: BTreeMap::new(),
                        catching_up: Vec::new(),
                    });
                    self.record.pending = None;
                }
                Plan::Offer(nodes) => {
                    let run = self.record.last.as_mut().unwrap();
                    for n in nodes {
                        if live.contains(&n.as_str()) {
                            self.rings.get_mut(n).unwrap().1 = Some(run.epoch);
                            run.acked.insert(n.clone());
                        }
                    }
                }
                Plan::SwitchSelf => {
                    let run = self.record.last.as_mut().unwrap();
                    let r = self.rings.get_mut(own).unwrap();
                    *r = (run.epoch, None);
                    run.phase = Phase::Switch;
                    run.switched.insert(own.to_owned());
                }
                Plan::Switch(nodes) => {
                    let run = self.record.last.as_mut().unwrap();
                    for n in nodes {
                        if live.contains(&n.as_str()) {
                            let r = self.rings.get_mut(n).unwrap();
                            *r = (run.epoch, None);
                            run.switched.insert(n.clone());
                        }
                    }
                }
                Plan::Finish => {
                    let run = self.record.last.as_mut().unwrap();
                    run.phase = Phase::Done;
                    run.catching_up = self
                        .rings
                        .keys()
                        .filter(|n| !run.switched.contains(*n))
                        .cloned()
                        .collect();
                }
                Plan::Wait(_) => {}
            }
            p
        }
    }

    #[test]
    fn happy_path_offer_switch_done() {
        let mut s = Sim::new(&["a", "b", "c"]);
        let all = ["a", "b", "c"];
        // Not due before a day on the configured secret.
        assert_eq!(s.tick("a", 1000, &all), Plan::Wait(None));
        assert!(matches!(
            s.tick("a", 1000 + DAY, &all),
            Plan::Start {
                reason: Reason::Scheduled,
                ..
            }
        ));
        assert_eq!(
            s.tick("a", 1001 + DAY, &all),
            Plan::Offer(vec!["b".into(), "c".into()])
        );
        assert_eq!(s.tick("a", 1002 + DAY, &all), Plan::SwitchSelf);
        assert_eq!(
            s.tick("a", 1003 + DAY, &all),
            Plan::Switch(vec!["b".into(), "c".into()])
        );
        assert_eq!(s.tick("a", 1004 + DAY, &all), Plan::Finish);
        let epoch = s.rings["a"].0;
        assert!(s.rings.values().all(|r| *r == (epoch, None)));
        // The next one is due INTERVAL after the key's epoch.
        assert_eq!(s.tick("a", epoch + 29 * DAY, &all), Plan::Wait(None));
        assert!(matches!(
            s.tick("a", epoch + 30 * DAY, &all),
            Plan::Start { .. }
        ));
    }

    #[test]
    fn a_node_that_is_down_does_not_hold_the_rotation_up() {
        let mut s = Sim::new(&["a", "b", "c"]);
        s.record.pending = Some(Request {
            revoke: false,
            by: None,
        });
        let up = ["a", "b"];
        assert!(matches!(
            s.tick("a", 10, &up),
            Plan::Start {
                reason: Reason::Manual,
                ..
            }
        ));
        assert_eq!(s.tick("a", 11, &up), Plan::Offer(vec!["b".into()]));
        assert_eq!(s.tick("a", 12, &up), Plan::SwitchSelf);
        assert_eq!(s.tick("a", 13, &up), Plan::Switch(vec!["b".into()]));
        assert_eq!(s.tick("a", 14, &up), Plan::Finish);
        assert_eq!(
            s.record.last.as_ref().unwrap().catching_up,
            vec!["c".to_owned()]
        );
        assert_eq!(s.rings["c"], (0, None), "c catches up by itself later");
    }

    #[test]
    fn a_live_node_that_refuses_holds_the_switch_back() {
        let mut s = Sim::new(&["a", "b"]);
        s.record.pending = Some(Request {
            revoke: false,
            by: None,
        });
        s.tick("a", 10, &["a"]);
        // b is live but its offer failed (not in `live` of the simulated answer).
        let mut f = facts(11, 0, Some((s.rings["a"].1.unwrap(), "h")), &["a", "b"]);
        f.own = "a".into();
        assert_eq!(plan(&mut s.record, &f), Plan::Offer(vec!["b".into()]));
        assert_eq!(
            plan(&mut s.record, &f),
            Plan::Offer(vec!["b".into()]),
            "never switches without b"
        );
    }

    #[test]
    fn a_new_controller_finishes_a_rotation_it_was_offered() {
        // a started and offered to b and c, then died after switching b only.
        let mut s = Sim::new(&["a", "b", "c"]);
        s.record.pending = Some(Request {
            revoke: false,
            by: None,
        });
        let all = ["a", "b", "c"];
        s.tick("a", 10, &all);
        s.tick("a", 11, &all);
        let e = s.rings["a"].1.unwrap();
        // b becomes controller with its own (empty) record; it holds the next key.
        let mut b = Record::default();
        let mut f = facts(20, 0, Some((e, "h")), &["b", "c"]);
        f.own = "b".into();
        f.term = 4;
        assert_eq!(plan(&mut b, &f), Plan::Offer(vec!["c".into()]));
        let run = b.last.as_ref().unwrap();
        assert_eq!((run.epoch, run.reason, run.term), (e, Reason::Resumed, 4));
        b.last.as_mut().unwrap().acked.insert("c".into());
        assert_eq!(plan(&mut b, &f), Plan::SwitchSelf);
    }

    #[test]
    fn a_rotator_restarted_after_its_own_switch_goes_on_switching() {
        let mut r = Record {
            last: Some(Run {
                epoch: 50,
                hash: "h".into(),
                phase: Phase::Offer,
                term: 3,
                reason: Reason::Scheduled,
                by: None,
                revoke: false,
                started_ms: 1,
                finished_ms: None,
                until_ms: None,
                acked: BTreeSet::from(["a".into(), "b".into()]),
                switched: BTreeSet::new(),
                errors: BTreeMap::new(),
                catching_up: Vec::new(),
            }),
            ..Record::default()
        };
        // Its ring already signs with epoch 50 and has no next key.
        let mut f = facts(100, 50, None, &["a", "b"]);
        f.previous_until_ms = Some(7000);
        assert_eq!(plan(&mut r, &f), Plan::Switch(vec!["b".into()]));
        let run = r.last.as_ref().unwrap();
        assert_eq!((run.phase, run.until_ms), (Phase::Switch, Some(7000)));
    }

    #[test]
    fn a_rotation_whose_key_was_lost_is_given_up() {
        let mut r = Record {
            last: Some(Run {
                epoch: 50,
                hash: "h".into(),
                phase: Phase::Offer,
                term: 3,
                reason: Reason::Scheduled,
                by: None,
                revoke: false,
                started_ms: 1,
                finished_ms: None,
                until_ms: None,
                acked: BTreeSet::new(),
                switched: BTreeSet::new(),
                errors: BTreeMap::new(),
                catching_up: Vec::new(),
            }),
            ..Record::default()
        };
        // An override reset the ring: epoch 0, no next key.
        let f = facts(100, 0, None, &["a"]);
        let p = plan(&mut r, &f);
        assert_eq!(r.last.as_ref().unwrap().phase, Phase::Abandoned);
        assert!(matches!(p, Plan::Wait(None) | Plan::Start { .. }));
    }

    #[test]
    fn env_managed_and_behind_hold_rotation_back() {
        let mut r = Record {
            pending: Some(Request {
                revoke: true,
                by: None,
            }),
            ..Record::default()
        };
        let mut f = facts(10 * DAY, 0, None, &["a"]);
        f.env = Some("env".into());
        assert_eq!(plan(&mut r, &f), Plan::Wait(Some("env".into())));
        f.env = None;
        f.behind = true;
        assert!(matches!(plan(&mut r, &f), Plan::Wait(Some(_))));
        f.behind = false;
        assert_eq!(
            plan(&mut r, &f),
            Plan::Start {
                reason: Reason::Manual,
                by: None,
                revoke: true
            }
        );
    }

    #[test]
    fn an_override_waits_a_day_before_the_first_rotation_again() {
        let mut r = Record::default();
        let f = facts(10 * DAY, 5 * DAY, None, &["a"]);
        assert_eq!(plan(&mut r, &f), Plan::Wait(None));
        assert!(r.first_seen_ms.is_none());
        // The config secret was changed: epoch 0 again, from now.
        let f = facts(20 * DAY, 0, None, &["a"]);
        assert_eq!(plan(&mut r, &f), Plan::Wait(None));
        assert_eq!(r.first_seen_ms, Some(20 * DAY));
        let f = facts(21 * DAY, 0, None, &["a"]);
        assert!(matches!(plan(&mut r, &f), Plan::Start { .. }));
    }

    #[test]
    fn epochs_only_grow() {
        assert_eq!(new_epoch(100, 0, None), 100);
        assert_eq!(new_epoch(100, 200, None), 201);
        assert_eq!(new_epoch(100, 50, Some(300)), 301);
    }

    #[test]
    fn grace_expiry_ends_with_the_key_ring() {
        use super::keyring::KeyFile;
        // The rotator's switch sets one deadline; every node's ring drops the old key then.
        let mut ring = KeyFile::bootstrap("bootstrap-secret-0123456789abcdef-0123");
        ring.offer(10, "rotated-secret-0123456789abcdef-012345")
            .unwrap();
        ring.switch(
            10,
            &keyring::hash("rotated-secret-0123456789abcdef-012345"),
            Some(10 + ms(GRACE)),
        )
        .unwrap();
        assert!(!ring.expire(10 + ms(GRACE) - 1));
        assert!(ring.expire(10 + ms(GRACE)));
    }

    #[test]
    fn the_record_survives_a_restart_and_holds_no_secret() {
        let dir = std::env::temp_dir().join(format!(
            "gammity-key-rotation-{}-{}",
            std::process::id(),
            crate::auth::crypto::random_hex(4).unwrap()
        ));
        let r = Rotation::new(&dir);
        r.edit(|rec| {
            rec.pending = Some(Request {
                revoke: false,
                by: Some("admin".into()),
            })
        });
        let again = Rotation::new(&dir);
        assert_eq!(again.record().pending.unwrap().by.as_deref(), Some("admin"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_constants_are_sane() {
        assert!(
            INTERVAL > GRACE * 3,
            "a grace period always ends before the next rotation"
        );
        assert!(FIRST_AFTER < INTERVAL);
    }
}
