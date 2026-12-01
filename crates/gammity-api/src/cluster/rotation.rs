//! Rotating the cluster secret without a restart and without anyone typing it (task 18.6).
//!
//! `POST /api/v1/cluster/secret/rotate` on any member starts a rotation that this node runs
//! (the *orchestrator*). It generates a new secret (256 random bits) and walks every node
//! through the three steps of AD-45's rotation, one phase after the other:
//!
//! 1. **accept**: every node writes the new secret as `next_secret` (it accepts requests
//!    signed with it). The orchestrator does so first, the others get it sealed with the
//!    cluster's sealing key over the signed transport (`POST /cluster/v1/secret`).
//! 2. **sign**: every node moves it to `secret` and the old one to `previous_secret` (it signs
//!    with the new secret and still accepts the old one).
//! 3. **retire**: every node removes `previous_secret`.
//!
//! A phase ends when every node confirmed its step; a node that is down is tried again every
//! few seconds. An administrator may skip the nodes that did not confirm after
//! [`FORCE_AFTER`] (`POST .../rotation/force`): such a node keeps the old secret and has to be
//! fixed by hand (or join again with a code). Until the sign phase starts a rotation can be
//! aborted (`DELETE .../rotation`): every node drops `next_secret` again.
//!
//! Every step goes through the node's normal config write path (a config version, an audit
//! record) and its keys are derived again at once ([`super::ClusterService::reload_keys`]).
//! Every step is idempotent, and the orchestrator keeps its state (no secret, only the
//! SHA-256 of the new one) in `<data_dir>/cluster/rotation.json`: after a restart of any node,
//! the orchestrator included, the rotation goes on where it was. The new secret itself lives
//! only in the config files (`next_secret`, then `secret`), so a rotation needs literal
//! secrets: a secret from an environment variable is rotated in that variable.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use gammity_config::MutationError;
use gammity_config::model::Cluster;
use gammity_config::secret::{Secret, SecretKind};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::{ClusterService, PREFIX};
use crate::ApiState;
use crate::auth::crypto::{ct_eq, sha256_hex};
use crate::pairing::{describe_error, now_ms, write_config};

/// How often the orchestrator works through a running rotation.
pub const TICK: Duration = Duration::from_secs(2);
/// How long a phase must have run before an administrator may skip the nodes that did not
/// confirm.
pub const FORCE_AFTER: Duration = Duration::from_secs(60);
/// What the sealed secret is called (associated data of the seal).
const SEAL_KIND: &str = "cluster-secret";

/// A phase of a rotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Every node accepts the new secret (`next_secret`).
    Accept,
    /// Every node signs with it (`secret`, the old one in `previous_secret`).
    Sign,
    /// Every node drops the old one.
    Retire,
    /// Every node drops `next_secret` again (an abort during the accept phase).
    Abort,
    /// Done: the new secret is the only one.
    Done,
    /// Aborted: the old secret is the only one.
    Aborted,
}

impl Phase {
    fn op(self) -> Option<Op> {
        match self {
            Self::Accept => Some(Op::Accept),
            Self::Sign => Some(Op::Promote),
            Self::Retire => Some(Op::Retire),
            Self::Abort => Some(Op::Abort),
            Self::Done | Self::Aborted => None,
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Accept => Self::Sign,
            Self::Sign => Self::Retire,
            Self::Retire | Self::Done => Self::Done,
            Self::Abort | Self::Aborted => Self::Aborted,
        }
    }

    /// Whether the rotation still has work.
    #[must_use]
    pub fn active(self) -> bool {
        self.op().is_some()
    }
}

/// The step of one node in the current phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    /// Not confirmed yet.
    Pending,
    /// Confirmed.
    Done,
    /// The last try failed (it is tried again).
    Failed,
    /// Skipped by an administrator.
    Skipped,
}

/// One node in the current phase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeStep {
    /// The step's state.
    pub state: StepState,
    /// Why the last try failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Unix ms of the last try.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<u64>,
    /// Tries in this phase.
    #[serde(default)]
    pub attempts: u32,
}

impl NodeStep {
    fn pending() -> Self {
        Self {
            state: StepState::Pending,
            error: None,
            at_ms: None,
            attempts: 0,
        }
    }

    fn finished(&self) -> bool {
        matches!(self.state, StepState::Done | StepState::Skipped)
    }
}

/// A rotation as the orchestrator keeps it (and `GET .../rotation` shows it). No secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RotationState {
    /// The id: the Unix ms of the start (also the generation of the sealed secret).
    pub id: u64,
    /// SHA-256 of the new secret, hex: what every step checks.
    pub hash: String,
    /// The phase.
    pub phase: Phase,
    /// Unix ms.
    pub started_ms: u64,
    /// Unix ms of the start of the phase.
    pub phase_started_ms: u64,
    /// Unix ms of the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_ms: Option<u64>,
    /// Who started it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<String>,
    /// The nodes in the current phase.
    pub nodes: BTreeMap<String, NodeStep>,
    /// Nodes skipped in an earlier phase (they keep the old secret).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
}

/// What `GET /api/v1/cluster/secret/rotation` answers.
#[derive(Debug, Clone, Serialize)]
pub struct RotationView {
    /// The last rotation this node ran (`null`: none).
    pub rotation: Option<RotationState>,
    /// Whether a rotation can be started here now.
    pub can_start: bool,
    /// Why not.
    pub blocked: Option<String>,
    /// Whether the nodes that did not confirm may be skipped now.
    pub can_force: bool,
    /// Whether the rotation can still be aborted.
    pub can_abort: bool,
    /// What the secrets of this node are now: `"single"`, `"accepting"` (a `next_secret`) or
    /// `"retiring"` (a `previous_secret`).
    pub local: &'static str,
}

/// A step a node is asked to take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    /// Write `next_secret`.
    Accept,
    /// Sign with it.
    Promote,
    /// Drop `previous_secret`.
    Retire,
    /// Drop `next_secret`.
    Abort,
}

/// The body of `POST /cluster/v1/secret`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretOp {
    /// The step.
    pub op: Op,
    /// The rotation id.
    pub rotation: u64,
    /// SHA-256 of the new secret, hex.
    pub hash: String,
    /// For `accept`: the new secret, sealed with the cluster's sealing key, URL-safe base64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed: Option<String>,
}

/// The answer of the control routes added by task 18.6 (always `200`, so the reason travels
/// in the signed body).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OpAnswer {
    /// Whether the step was taken (or had been taken before).
    pub ok: bool,
    /// Why not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl OpAnswer {
    /// The answer of a result.
    #[must_use]
    pub fn of(r: Result<(), String>) -> Self {
        match r {
            Ok(()) => Self {
                ok: true,
                error: None,
            },
            Err(e) => Self {
                ok: false,
                error: Some(e),
            },
        }
    }
}

/// The rotation this node orchestrates.
#[derive(Debug)]
pub struct Rotation {
    path: PathBuf,
    state: Mutex<Option<RotationState>>,
    wake: tokio::sync::Notify,
}

fn hash_of(secret: &Secret) -> Option<String> {
    secret.literal().map(|s| sha256_hex(s.as_bytes()))
}

fn same(a: Option<String>, b: &str) -> bool {
    a.is_some_and(|a| ct_eq(a.as_bytes(), b.as_bytes()))
}

impl Rotation {
    /// The rotation kept in `data_dir/cluster/rotation.json` (none when absent).
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        let path = data_dir.join("cluster").join("rotation.json");
        let state = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        Self {
            path,
            state: Mutex::new(state),
            wake: tokio::sync::Notify::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<RotationState>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn persist(&self, state: &RotationState) {
        let write = || -> std::io::Result<()> {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = self.path.with_extension("json.tmp");
            std::fs::write(
                &tmp,
                serde_json::to_vec_pretty(state).map_err(std::io::Error::other)?,
            )?;
            std::fs::rename(&tmp, &self.path)
        };
        if let Err(e) = write() {
            tracing::warn!(file = %self.path.display(), "cannot keep the state of the secret rotation: {e}");
        }
    }

    /// The state now.
    #[must_use]
    pub fn state(&self) -> Option<RotationState> {
        self.lock().clone()
    }

    /// What the API shows.
    #[must_use]
    pub fn view(&self, cluster: &Cluster) -> RotationView {
        let state = self.state();
        let active = state.as_ref().is_some_and(|s| s.phase.active());
        let blocked = if active {
            Some("a rotation is running".to_owned())
        } else {
            start_blocker(cluster)
        };
        let can_force = state.as_ref().is_some_and(|s| {
            s.phase.active()
                && s.nodes.values().any(|n| !n.finished())
                && now_ms().saturating_sub(s.phase_started_ms)
                    >= u64::try_from(FORCE_AFTER.as_millis()).unwrap_or(u64::MAX)
        });
        let can_abort = state.as_ref().is_some_and(|s| s.phase == Phase::Accept);
        let local = if cluster.next_secret.is_some() {
            "accepting"
        } else if cluster.previous_secret.is_some() {
            "retiring"
        } else {
            "single"
        };
        RotationView {
            rotation: state,
            can_start: blocked.is_none(),
            blocked,
            can_force,
            can_abort,
            local,
        }
    }

    /// Starts a rotation run by this node: generates the new secret, accepts it here, and
    /// lets the loop do the rest.
    pub async fn start(
        &self,
        api: &ApiState,
        service: &ClusterService,
    ) -> Result<RotationState, String> {
        let cluster = service.current();
        if self.state().is_some_and(|s| s.phase.active()) {
            return Err("a rotation is running already".to_owned());
        }
        if let Some(why) = start_blocker(&cluster) {
            return Err(why);
        }
        let secret = crate::secrets::generate().ok_or("no random bytes available")?;
        let hash = sha256_hex(secret.as_bytes());
        let id = now_ms();
        // Accepted here first: from now on the new secret is in this node's config, and the
        // state file holds only its hash.
        apply(
            api,
            service,
            &service.inner.own_id,
            Op::Accept,
            &hash,
            Some(secret.as_str()),
        )
        .await?;
        let state = RotationState {
            id,
            hash,
            phase: Phase::Accept,
            started_ms: id,
            phase_started_ms: id,
            finished_ms: None,
            started_by: crate::routes::mutate::actor_label(),
            nodes: steps(&cluster, Some(&service.inner.own_id)),
            skipped: Vec::new(),
        };
        self.persist(&state);
        *self.lock() = Some(state.clone());
        api.audit().event(
            "cluster.secret_rotation_started",
            None,
            json!({ "rotation": id, "nodes": cluster.nodes.len() }),
            false,
            None,
        );
        self.wake.notify_one();
        Ok(state)
    }

    /// Skips the nodes that have not confirmed the current phase (an administrator decided).
    pub fn force(&self) -> Result<RotationState, String> {
        let mut guard = self.lock();
        let state = guard.as_mut().ok_or("no rotation is running")?;
        if !state.phase.active() {
            return Err("no rotation is running".to_owned());
        }
        if now_ms().saturating_sub(state.phase_started_ms)
            < u64::try_from(FORCE_AFTER.as_millis()).unwrap_or(u64::MAX)
        {
            return Err(format!(
                "give the nodes at least {} s before skipping them",
                FORCE_AFTER.as_secs()
            ));
        }
        for (id, step) in &mut state.nodes {
            if !step.finished() {
                step.state = StepState::Skipped;
                if !state.skipped.contains(id) {
                    state.skipped.push(id.clone());
                }
            }
        }
        let copy = state.clone();
        drop(guard);
        self.persist(&copy);
        self.wake.notify_one();
        Ok(copy)
    }

    /// Aborts a rotation that is still in its accept phase.
    pub fn abort(&self, cluster: &Cluster) -> Result<RotationState, String> {
        let mut guard = self.lock();
        let state = guard.as_mut().ok_or("no rotation is running")?;
        if state.phase != Phase::Accept {
            return Err(
                "only a rotation in its accept phase can be aborted; let it finish".to_owned(),
            );
        }
        state.phase = Phase::Abort;
        state.phase_started_ms = now_ms();
        state.nodes = steps(cluster, None);
        let copy = state.clone();
        drop(guard);
        self.persist(&copy);
        self.wake.notify_one();
        Ok(copy)
    }

    /// The loop of the orchestrator: works through a running rotation every [`TICK`] (and at
    /// once after a start, a force or an abort).
    pub async fn run(&self, api: ApiState, service: ClusterService, cancel: CancellationToken) {
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.wake.notified() => {}
                () = tokio::time::sleep(TICK) => {}
            }
            if self.state().is_some_and(|s| s.phase.active()) {
                self.tick(&api, &service).await;
            }
        }
    }

    async fn tick(&self, api: &ApiState, service: &ClusterService) {
        let Some(mut state) = self.state() else {
            return;
        };
        let Some(op) = state.phase.op() else {
            return;
        };
        let cluster = service.current();
        // Nodes that joined during the rotation take part from now on.
        for n in &cluster.nodes {
            if !state.skipped.contains(&n.id) {
                state
                    .nodes
                    .entry(n.id.clone())
                    .or_insert_with(NodeStep::pending);
            }
        }
        state.nodes.retain(|id, _| cluster.node(id).is_some());
        let own = service.inner.own_id.clone();
        // For `accept` the new secret is read from this node's own `next_secret`.
        let secret = if op == Op::Accept {
            match cluster.next_secret.as_ref().and_then(Secret::literal) {
                Some(s) if same(Some(sha256_hex(s.as_bytes())), &state.hash) => Some(s.to_owned()),
                _ => {
                    tracing::error!(
                        "the secret rotation lost its new secret (next_secret was changed by hand): aborting it"
                    );
                    state.phase = Phase::Abort;
                    state.phase_started_ms = now_ms();
                    state.nodes = steps(&cluster, None);
                    self.store(state);
                    return;
                }
            }
        } else {
            None
        };
        let pending: Vec<String> = state
            .nodes
            .iter()
            .filter(|(_, s)| !s.finished())
            .map(|(id, _)| id.clone())
            .collect();
        let results = futures_util::future::join_all(pending.iter().map(|id| {
            let secret = secret.as_deref();
            let hash = state.hash.clone();
            let rotation = state.id;
            let own = own.clone();
            async move {
                let r = if *id == own {
                    apply(api, service, &own, op, &hash, secret).await
                } else {
                    send(service, id, op, rotation, &hash, secret).await
                };
                (id.clone(), r)
            }
        }))
        .await;
        let now = now_ms();
        for (id, r) in results {
            if let Some(step) = state.nodes.get_mut(&id) {
                step.attempts += 1;
                step.at_ms = Some(now);
                match r {
                    Ok(()) => {
                        step.state = StepState::Done;
                        step.error = None;
                    }
                    Err(e) => {
                        if step.state != StepState::Failed || step.error.as_deref() != Some(&e) {
                            tracing::info!(node = %id, op = ?op, "secret rotation step not taken yet: {e}");
                        }
                        step.state = StepState::Failed;
                        step.error = Some(e);
                    }
                }
            }
        }
        // A newer start, force or abort replaced the state meanwhile: keep that one.
        if self
            .state()
            .is_some_and(|s| s.id != state.id || s.phase != state.phase)
        {
            return;
        }
        // Merge in skips an administrator made while the steps ran.
        if let Some(current) = self.state() {
            for (id, step) in &current.nodes {
                if step.state == StepState::Skipped
                    && let Some(mine) = state.nodes.get_mut(id)
                    && !mine.finished()
                {
                    mine.state = StepState::Skipped;
                }
            }
            for id in current.skipped {
                if !state.skipped.contains(&id) {
                    state.skipped.push(id);
                }
            }
        }
        if state.nodes.values().all(NodeStep::finished) {
            let from = state.phase;
            state.phase = state.phase.next();
            state.phase_started_ms = now;
            tracing::info!(from = ?from, to = ?state.phase, "secret rotation phase complete");
            if state.phase.active() {
                state.nodes = cluster
                    .nodes
                    .iter()
                    .filter(|n| !state.skipped.contains(&n.id))
                    .map(|n| (n.id.clone(), NodeStep::pending()))
                    .collect();
            } else {
                state.finished_ms = Some(now);
                let action = if state.phase == Phase::Done {
                    "cluster.secret_rotation_done"
                } else {
                    "cluster.secret_rotation_aborted"
                };
                api.audit().event(
                    action,
                    None,
                    json!({ "rotation": state.id, "skipped": state.skipped }),
                    false,
                    None,
                );
            }
        }
        self.store(state);
    }

    fn store(&self, state: RotationState) {
        self.persist(&state);
        *self.lock() = Some(state);
    }
}

/// Why a rotation cannot start with `cluster`; `None` when it can.
fn start_blocker(cluster: &Cluster) -> Option<String> {
    if !matches!(cluster.secret.kind(), SecretKind::Literal) {
        return Some(
            "the cluster secret comes from an environment variable: rotate it there (set next_secret, then secret and previous_secret, on every node)".to_owned(),
        );
    }
    if cluster.next_secret.is_some() {
        return Some("next_secret is set: another rotation is under way".to_owned());
    }
    if cluster.previous_secret.is_some() {
        return Some("previous_secret is set: the last rotation has not finished".to_owned());
    }
    None
}

fn steps(cluster: &Cluster, done: Option<&str>) -> BTreeMap<String, NodeStep> {
    cluster
        .nodes
        .iter()
        .map(|n| {
            let mut s = NodeStep::pending();
            if done == Some(n.id.as_str()) {
                s.state = StepState::Done;
                s.at_ms = Some(now_ms());
                s.attempts = 1;
            }
            (n.id.clone(), s)
        })
        .collect()
}

/// Asks node `to` to take step `op`.
async fn send(
    service: &ClusterService,
    to: &str,
    op: Op,
    rotation: u64,
    hash: &str,
    secret: Option<&str>,
) -> Result<(), String> {
    let cluster = service.current();
    let url = cluster
        .node(to)
        .map(|n| n.url.clone())
        .ok_or("not in the cluster")?;
    let sealed = match secret {
        Some(s) => Some(crate::secrets::base64url(
            &service
                .sealer()
                .seal(s.as_bytes(), SEAL_KIND, rotation)
                .map_err(|e| e.to_string())?,
        )),
        None => None,
    };
    let body = SecretOp {
        op,
        rotation,
        hash: hash.to_owned(),
        sealed,
    };
    let path = format!("{PREFIX}/secret");
    let call = service.call(to, &url, &path, 4096, Duration::from_secs(5));
    let (answer, _) = service
        .client()
        .post_json::<SecretOp, OpAnswer>(&call, &body)
        .await
        .map_err(|e| super::describe_fetch(&e))?;
    if answer.ok {
        Ok(())
    } else {
        Err(answer.error.unwrap_or_else(|| "refused".to_owned()))
    }
}

/// `POST /cluster/v1/secret` from node `from`: opens the sealed secret and takes the step.
pub(crate) async fn serve(
    api: &ApiState,
    service: &ClusterService,
    from: &str,
    body: SecretOp,
) -> OpAnswer {
    let secret = match (body.op, body.sealed.as_deref()) {
        (Op::Accept, Some(sealed)) => {
            let Some(bytes) = crate::secrets::base64url_decode(sealed) else {
                return OpAnswer::of(Err("malformed sealed secret".to_owned()));
            };
            match service.sealer().open(&bytes, SEAL_KIND, body.rotation) {
                Ok(plain) => match String::from_utf8(plain) {
                    Ok(s) => Some(zeroize::Zeroizing::new(s)),
                    Err(_) => return OpAnswer::of(Err("malformed sealed secret".to_owned())),
                },
                Err(e) => return OpAnswer::of(Err(e.to_string())),
            }
        }
        (Op::Accept, None) => return OpAnswer::of(Err("the new secret is missing".to_owned())),
        _ => None,
    };
    tracing::debug!(from, op = ?body.op, "secret rotation step asked");
    OpAnswer::of(
        apply(
            api,
            service,
            from,
            body.op,
            &body.hash,
            secret.as_deref().map(String::as_str),
        )
        .await,
    )
}

/// Takes step `op` of the rotation whose new secret has SHA-256 `hash` on this node: writes
/// the config (when it is not taken already) and derives the keys again.
async fn apply(
    api: &ApiState,
    service: &ClusterService,
    asked_by: &str,
    op: Op,
    hash: &str,
    secret: Option<&str>,
) -> Result<(), String> {
    if let Some(s) = secret
        && !same(Some(sha256_hex(s.as_bytes())), hash)
    {
        return Err("the new secret does not match its hash".to_owned());
    }
    let hash = hash.to_owned();
    let secret = secret.map(|s| zeroize::Zeroizing::new(s.to_owned()));
    let own = service.inner.own_id.clone();
    let action = match op {
        Op::Accept => "cluster.secret_accept",
        Op::Promote => "cluster.secret_promote",
        Op::Retire => "cluster.secret_retire",
        Op::Abort => "cluster.secret_abort",
    };
    let name = if asked_by == own {
        "rotation".to_owned()
    } else {
        format!("cluster:{asked_by}")
    };
    let result = write_config(api, &name, action, json!({ "step": action }), move |c| {
        let cluster = c
            .cluster
            .as_mut()
            .filter(|c| c.id == own)
            .ok_or_else(|| MutationError::rejected(409, "no_cluster", "no cluster section"))?;
        step(cluster, op, &hash, secret.as_deref().map(String::as_str))
    })
    .await;
    // Not inside the closure: the keys follow the config that was written (or that already
    // had the step).
    service.reload_keys();
    result.map_err(|e| describe_error(&e))
}

/// The change of step `op` to one cluster section (pure, idempotent).
fn step(
    cluster: &mut Cluster,
    op: Op,
    hash: &str,
    secret: Option<&str>,
) -> Result<(), MutationError> {
    let conflict = |m: &str| MutationError::rejected(409, "rotation", m);
    match op {
        Op::Accept => {
            if same(hash_of(&cluster.secret), hash)
                || cluster
                    .next_secret
                    .as_ref()
                    .is_some_and(|n| same(hash_of(n), hash))
            {
                return Ok(());
            }
            if cluster.next_secret.is_some() {
                return Err(conflict(
                    "another rotation is under way here (next_secret is set)",
                ));
            }
            if cluster.previous_secret.is_some() {
                return Err(conflict(
                    "the last rotation has not finished here (previous_secret is set)",
                ));
            }
            if !matches!(cluster.secret.kind(), SecretKind::Literal) {
                return Err(conflict(
                    "the cluster secret comes from an environment variable here",
                ));
            }
            let secret = secret.ok_or_else(|| conflict("the new secret is missing"))?;
            cluster.next_secret = Some(Secret::new(secret));
        }
        Op::Promote => {
            if same(hash_of(&cluster.secret), hash) {
                return Ok(());
            }
            let next = cluster
                .next_secret
                .take()
                .filter(|n| same(hash_of(n), hash))
                .ok_or_else(|| conflict("this node has not accepted the new secret"))?;
            let old = std::mem::replace(&mut cluster.secret, next);
            cluster.previous_secret = Some(old);
        }
        Op::Retire => {
            if !same(hash_of(&cluster.secret), hash) {
                return Err(conflict("this node does not sign with the new secret yet"));
            }
            cluster.previous_secret = None;
        }
        Op::Abort => {
            if cluster
                .next_secret
                .as_ref()
                .is_some_and(|n| same(hash_of(n), hash))
            {
                cluster.next_secret = None;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const OLD: &str = "old-cluster-secret-0123456789abcdef-012";
    const NEW: &str = "new-cluster-secret-0123456789abcdef-012";

    fn cluster() -> Cluster {
        serde_json::from_value(json!({
            "id": "a", "secret": OLD, "allow_plaintext": true,
            "nodes": [{ "id": "a", "url": "http://127.0.0.1:1" }]
        }))
        .unwrap()
    }

    #[test]
    fn the_three_steps_are_idempotent_and_in_order() {
        let h = sha256_hex(NEW.as_bytes());
        let mut c = cluster();
        // Promote before accept is refused.
        assert!(step(&mut c, Op::Promote, &h, None).is_err());
        step(&mut c, Op::Accept, &h, Some(NEW)).unwrap();
        assert_eq!(c.next_secret.as_ref().unwrap().raw(), NEW);
        step(&mut c, Op::Accept, &h, Some(NEW)).unwrap();
        // Retire before promote is refused.
        assert!(step(&mut c, Op::Retire, &h, None).is_err());
        step(&mut c, Op::Promote, &h, None).unwrap();
        assert_eq!(c.secret.raw(), NEW);
        assert_eq!(c.previous_secret.as_ref().unwrap().raw(), OLD);
        assert!(c.next_secret.is_none());
        step(&mut c, Op::Promote, &h, None).unwrap();
        // An accept after the promotion is fine (a retry that crossed).
        step(&mut c, Op::Accept, &h, Some(NEW)).unwrap();
        assert!(c.next_secret.is_none());
        step(&mut c, Op::Retire, &h, None).unwrap();
        step(&mut c, Op::Retire, &h, None).unwrap();
        assert!(c.previous_secret.is_none());
        assert_eq!(c.secret.raw(), NEW);
    }

    #[test]
    fn a_second_rotation_and_env_secrets_are_refused() {
        let h = sha256_hex(NEW.as_bytes());
        let mut c = cluster();
        step(&mut c, Op::Accept, &h, Some(NEW)).unwrap();
        let other = "another-secret-of-enough-length-0123456789";
        assert!(
            step(
                &mut c,
                Op::Accept,
                &sha256_hex(other.as_bytes()),
                Some(other)
            )
            .is_err()
        );
        // Abort only drops our own next secret.
        step(&mut c, Op::Abort, &sha256_hex(other.as_bytes()), None).unwrap();
        assert!(c.next_secret.is_some());
        step(&mut c, Op::Abort, &h, None).unwrap();
        assert!(c.next_secret.is_none());
        let mut env = cluster();
        env.secret = Secret::new("${env:CLUSTER_SECRET}");
        assert!(step(&mut env, Op::Accept, &h, Some(NEW)).is_err());
        assert!(start_blocker(&env).is_some());
        assert!(start_blocker(&cluster()).is_none());
    }

    #[test]
    fn the_state_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!(
            "gammity-rotation-{}-{}",
            std::process::id(),
            crate::auth::crypto::random_hex(4).unwrap()
        ));
        let r = Rotation::new(&dir);
        let state = RotationState {
            id: 1,
            hash: sha256_hex(NEW.as_bytes()),
            phase: Phase::Sign,
            started_ms: 1,
            phase_started_ms: 2,
            finished_ms: None,
            started_by: None,
            nodes: steps(&cluster(), None),
            skipped: Vec::new(),
        };
        r.store(state.clone());
        let again = Rotation::new(&dir);
        assert_eq!(again.state(), Some(state));
        let text = std::fs::read_to_string(dir.join("cluster").join("rotation.json")).unwrap();
        assert!(!text.contains(NEW), "the state file holds no secret");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn phases_follow_each_other() {
        assert_eq!(Phase::Accept.next(), Phase::Sign);
        assert_eq!(Phase::Sign.next(), Phase::Retire);
        assert_eq!(Phase::Retire.next(), Phase::Done);
        assert_eq!(Phase::Abort.next(), Phase::Aborted);
        assert!(!Phase::Done.active());
    }
}
