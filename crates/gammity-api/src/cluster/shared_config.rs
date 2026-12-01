//! Shared configuration through the controller (AD-55 as amended, task 15.3): the driver on
//! every node.
//!
//! - **Candidates** keep the shared state ([`super::shared_store`]) and answer the controller's
//!   `put`, `commit`, `adopt` and `fetch` (`POST /cluster/v1/shared/...`).
//! - **The controller** adopts the newest committed revision among a majority of the
//!   candidates when it starts its term (or seeds the first one from its own config), writes it
//!   again in its own term, and only then accepts changes of shared config. A change runs
//!   through the one path every config change takes ([`crate::routes::mutate`]): validated for
//!   the controller itself, stored on a majority (put, then commit), and only then written to
//!   the controller's file and acknowledged. It serves its committed state on
//!   `GET /cluster/v1/shared` and names its revision in its status document.
//! - **Every node** (the controller too) fetches the state when the revision its controller
//!   names differs from the one it applied, writes it over its own config
//!   ([`gammity_config::shared::overlay`]), validates the result and applies it with
//!   [`gammity_config::ConfigStore::apply_mutation_as`] (source `cluster`, a config version and
//!   an audit record `cluster:<controller>`). A result that does not validate is refused as a
//!   whole: the node keeps its last good config and reports `config_out_of_sync` (status,
//!   event, metric) until a later revision or a local change makes it valid.
//! - A node that is not the controller refuses a change of shared config with
//!   `409 not_controller` and the controller's URLs; changes of its local parts work as before.
//!
//! The state travels sealed ([`crate::peer::seal`], kind `shared-config/<term>`, generation
//! `seq`) and is never logged.

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use futures_util::future::join_all;
use gammity_config::model::Config;
use gammity_config::shared::{self, Manifest};
use gammity_config::{MutationError, MutationMeta, Revision, SharedTag, VersionSource};
use gammity_core::{StreamEvent, StreamEventKind, StreamId};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::controller::settings_of;
use super::shared_store::{Refusal, SharedFiles, SharedRev, SharedState, Voter, is_majority};
use super::{ClusterService, PREFIX};
use crate::ApiState;
use crate::dto::SharedSync;
use crate::peer::auth::{hex, now_ms};

/// Interval of the driver.
pub const TICK: Duration = Duration::from_millis(200);
/// Longest a put, commit, adopt or fetch may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(3);
/// Largest answer of a fetch (the hex of a sealed state).
const FETCH_LIMIT: usize = crate::peer::RESPONSE_LIMIT;
/// Largest body of a put (the hex of a sealed state, a little JSON around it).
pub const PUT_BODY_LIMIT: usize = crate::peer::RESPONSE_LIMIT + 4096;

/// The body of a put: the revision and the sealed state, hex.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutBody {
    /// The revision.
    pub rev: SharedRev,
    /// The sealed state, hex.
    pub payload: String,
}

/// The body of a commit or fetch.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevBody {
    /// The revision.
    pub rev: SharedRev,
}

/// The body of an adopt.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdoptBody {
    /// The term of the new controller.
    pub term: u64,
}

/// The answer of a candidate.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VoteAnswer {
    /// Accepted.
    pub ok: bool,
    /// Why not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// For an adopt: the candidate's committed revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed: Option<SharedRev>,
    /// For a fetch, and on `GET /shared`: the revision and its sealed state, hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<SharedRev>,
    /// The sealed state, hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<String>,
}

impl VoteAnswer {
    fn refused(r: Refusal) -> Self {
        Self {
            ok: false,
            reason: Some(r.as_str().to_owned()),
            ..Self::default()
        }
    }

    fn ok() -> Self {
        Self {
            ok: true,
            ..Self::default()
        }
    }
}

/// How a write of the shared state ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// A majority committed it.
    Acked,
    /// The put did not reach a majority: it is not and never will be committed.
    Failed,
    /// The commit did not reach a majority: the next controller decides.
    Unknown,
}

/// What the controller writes from.
#[derive(Debug, Default)]
struct Writer {
    /// The term the controller adopted in.
    term: Option<u64>,
    /// The term `next_seq` counts in.
    seq_term: u64,
    /// The next counter of that term.
    next_seq: u64,
    /// The newest acknowledged state.
    base: Option<Arc<SharedState>>,
}

/// What this node publishes about the shared config.
#[derive(Debug, Clone, Default)]
struct Published {
    /// The controller's acknowledged state (served to the other nodes).
    committed: Option<Arc<SharedState>>,
    /// The newest state fetched from the controller.
    fetched: Option<Arc<SharedState>>,
    /// The revision applied last.
    applied: Option<SharedRev>,
    /// The local config revision that was checked against the applied state.
    checked: Option<Revision>,
    /// The refused revision and why.
    refused: Option<(SharedRev, Vec<String>)>,
    /// The refused revision that was reported as an event.
    reported: Option<SharedRev>,
}

#[derive(Debug)]
struct Inner {
    own_id: String,
    files: SharedFiles,
    voter: Mutex<Option<Voter>>,
    voter_error: Option<String>,
    writer: Mutex<Writer>,
    published: RwLock<Published>,
}

/// The shared config of this node. Cheap to clone.
#[derive(Debug, Clone)]
pub struct SharedConfig {
    inner: Arc<Inner>,
}

impl SharedConfig {
    /// The driver of node `own_id` with its files under `data_dir`. Files that cannot be read
    /// keep this node from storing the shared state (it could forget a promise); the reason is
    /// logged.
    #[must_use]
    pub fn new(own_id: &str, data_dir: &std::path::Path) -> Self {
        let files = SharedFiles::in_data_dir(data_dir);
        let (voter, voter_error) = match files.load() {
            Ok(v) => (Some(v), None),
            Err(e) => {
                let message = format!(
                    "cannot read the shared config files in {}: {e}; this node does not store the shared config until this is fixed",
                    data_dir.join("cluster").display()
                );
                tracing::error!("{message}");
                (None, Some(message))
            }
        };
        Self {
            inner: Arc::new(Inner {
                own_id: own_id.to_owned(),
                files,
                voter: Mutex::new(voter),
                voter_error,
                writer: Mutex::new(Writer::default()),
                published: RwLock::new(Published::default()),
            }),
        }
    }

    fn published(&self) -> Published {
        self.inner
            .published
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn publish(&self, f: impl FnOnce(&mut Published)) {
        f(&mut self
            .inner
            .published
            .write()
            .unwrap_or_else(PoisonError::into_inner));
    }

    /// The part of the status document.
    #[must_use]
    pub fn status(&self, config: &Config) -> SharedSync {
        let p = self.published();
        SharedSync {
            enabled: config
                .cluster
                .as_ref()
                .is_some_and(gammity_config::model::Cluster::shares_config),
            committed: p.committed.as_ref().map(|s| s.rev),
            applied: p.applied,
            out_of_sync: p.refused.is_some(),
            problems: p.refused.as_ref().map(|r| r.1.clone()).unwrap_or_default(),
            refused: p.refused.as_ref().map(|r| r.0),
        }
    }

    /// The state this node applied last, when it still has it (the controller's committed
    /// one, or the one fetched from the controller).
    #[must_use]
    pub fn applied_state(&self) -> Option<Arc<SharedState>> {
        let p = self.published();
        let applied = p.applied?;
        [p.committed, p.fetched]
            .into_iter()
            .flatten()
            .find(|s| s.rev == applied)
    }

    // ---- candidate side --------------------------------------------------------------

    /// Runs `f` on the voter and persists what it changed before returning its answer.
    async fn vote<T>(
        &self,
        state: Option<SharedState>,
        f: impl FnOnce(&mut Voter) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        let mut guard = self.inner.voter.lock().await;
        let Some(voter) = guard.as_mut() else {
            return Err(Refusal::Storage);
        };
        let before = voter.clone();
        let answer = f(voter)?;
        let pruned = voter.prune();
        let record = voter.record().clone();
        let files = self.inner.files.clone();
        let changed_record = record != *before.record();
        let written = tokio::task::spawn_blocking(move || {
            if let Some(state) = &state {
                files.store_state(state)?;
            }
            if changed_record {
                files.store_record(&record)?;
            }
            Ok::<_, std::io::Error>(())
        })
        .await
        .map_err(std::io::Error::other)
        .and_then(|r| r);
        if let Err(e) = written {
            tracing::error!("cannot write the shared config files, refusing: {e}");
            *voter = before;
            return Err(Refusal::Storage);
        }
        if !pruned.is_empty() {
            let files = self.inner.files.clone();
            drop(tokio::task::spawn_blocking(move || {
                files.remove_states(&pruned)
            }));
        }
        Ok(answer)
    }

    /// A put: `state` is opened and stored.
    pub async fn on_put(&self, svc: &ClusterService, body: PutBody) -> VoteAnswer {
        let Some(state) = open_state(svc, body.rev, &body.payload) else {
            return VoteAnswer {
                ok: false,
                reason: Some("invalid".to_owned()),
                ..VoteAnswer::default()
            };
        };
        let rev = state.rev;
        match self.vote(Some(state), |v| v.on_put(rev)).await {
            Ok(()) => VoteAnswer::ok(),
            Err(r) => VoteAnswer::refused(r),
        }
    }

    /// A commit.
    pub async fn on_commit(&self, body: &RevBody) -> VoteAnswer {
        match self.vote(None, |v| v.on_commit(body.rev)).await {
            Ok(()) => VoteAnswer::ok(),
            Err(r) => VoteAnswer::refused(r),
        }
    }

    /// An adopt.
    pub async fn on_adopt(&self, body: &AdoptBody) -> VoteAnswer {
        match self.vote(None, |v| v.on_adopt(body.term)).await {
            Ok(committed) => VoteAnswer {
                ok: true,
                committed,
                ..VoteAnswer::default()
            },
            Err(r) => VoteAnswer::refused(r),
        }
    }

    /// A fetch of a revision this candidate holds.
    pub async fn on_fetch(&self, svc: &ClusterService, body: &RevBody) -> VoteAnswer {
        let holds = self
            .inner
            .voter
            .lock()
            .await
            .as_ref()
            .is_some_and(|v| v.holds(body.rev));
        if !holds {
            return VoteAnswer::refused(Refusal::Unknown);
        }
        let files = self.inner.files.clone();
        let rev = body.rev;
        match tokio::task::spawn_blocking(move || files.read_state(rev)).await {
            Ok(Ok(state)) => match seal_state(svc, &state) {
                Some(payload) => VoteAnswer {
                    ok: true,
                    rev: Some(rev),
                    payload: Some(payload),
                    ..VoteAnswer::default()
                },
                None => VoteAnswer::refused(Refusal::Storage),
            },
            _ => VoteAnswer::refused(Refusal::Storage),
        }
    }

    /// `GET /cluster/v1/shared`: the controller's acknowledged state.
    #[must_use]
    pub fn serve(&self, svc: &ClusterService) -> VoteAnswer {
        let Some(state) = self.published().committed else {
            return VoteAnswer::refused(Refusal::Unknown);
        };
        match seal_state(svc, &state) {
            Some(payload) => VoteAnswer {
                ok: true,
                rev: Some(state.rev),
                payload: Some(payload),
                ..VoteAnswer::default()
            },
            None => VoteAnswer::refused(Refusal::Storage),
        }
    }

    // ---- controller side -------------------------------------------------------------

    /// The term in which this node is controller and has adopted the shared state: only
    /// then does it accept changes of shared config.
    pub async fn ready_term(&self, svc: &ClusterService) -> Option<u64> {
        let term = svc.controller().controller_term()?;
        (self.inner.writer.lock().await.term == Some(term)).then_some(term)
    }

    /// Sends `state` to every candidate in two steps and says how it ended.
    async fn replicate(&self, svc: &ClusterService, state: &SharedState) -> Outcome {
        let cluster = svc.current();
        let candidates = settings_of(&cluster).candidates;
        let n = candidates.len();
        let Some(payload) = seal_state(svc, state) else {
            return Outcome::Failed;
        };
        let rev = state.rev;
        let puts = candidates.iter().map(|id| {
            let payload = payload.clone();
            async move {
                let ok = if *id == self.inner.own_id {
                    self.vote(Some(state.clone()), |v| v.on_put(rev))
                        .await
                        .is_ok()
                } else {
                    let body = PutBody { rev, payload };
                    self.ask(svc, id, "put", &body, 4096)
                        .await
                        .is_some_and(|a| a.ok)
                };
                (id.clone(), ok)
            }
        });
        let ackers: Vec<String> = join_all(puts)
            .await
            .into_iter()
            .filter(|(_, ok)| *ok)
            .map(|(id, _)| id)
            .collect();
        if !is_majority(ackers.len(), n) {
            return Outcome::Failed;
        }
        let commits = ackers.iter().map(|id| async move {
            if *id == self.inner.own_id {
                self.vote(None, |v| v.on_commit(rev)).await.is_ok()
            } else {
                self.ask(svc, id, "commit", &RevBody { rev }, 4096)
                    .await
                    .is_some_and(|a| a.ok)
            }
        });
        let committed = join_all(commits).await.into_iter().filter(|ok| *ok).count();
        if is_majority(committed, n) {
            Outcome::Acked
        } else {
            Outcome::Unknown
        }
    }

    async fn ask<B: Serialize>(
        &self,
        svc: &ClusterService,
        peer: &str,
        route: &str,
        body: &B,
        limit: usize,
    ) -> Option<VoteAnswer> {
        let cluster = svc.current();
        let url = cluster.node(peer)?.url.clone();
        let path = format!("{PREFIX}/shared/{route}");
        let call = svc.call(peer, &url, &path, limit, CALL_TIMEOUT);
        match svc.client().post_json::<B, VoteAnswer>(&call, body).await {
            Ok((answer, _)) => Some(answer),
            Err(e) => {
                tracing::debug!(node = %peer, route, "shared config call failed: {e:?}");
                None
            }
        }
    }

    /// Adopts the shared state in `term`: the highest committed revision among a majority of
    /// the candidates (or a first one from this node's config), written again in this term.
    async fn adopt(&self, svc: &ClusterService, term: u64) {
        let mut writer = self.inner.writer.lock().await;
        if writer.term == Some(term) {
            return;
        }
        if writer.seq_term != term {
            writer.seq_term = term;
            writer.next_seq = 1;
        }
        let cluster = svc.current();
        let candidates = settings_of(&cluster).candidates;
        let asks = candidates.iter().map(|id| async move {
            let answer = if *id == self.inner.own_id {
                self.vote(None, |v| v.on_adopt(term)).await.ok()
            } else {
                self.ask(svc, id, "adopt", &AdoptBody { term }, 4096)
                    .await
                    .filter(|a| a.ok)
                    .map(|a| a.committed)
            };
            (id.clone(), answer)
        });
        let answers: Vec<(String, Option<SharedRev>)> = join_all(asks)
            .await
            .into_iter()
            .filter_map(|(id, a)| a.map(|c| (id, c)))
            .collect();
        if !is_majority(answers.len(), candidates.len()) {
            tracing::debug!(term, "shared config: no majority for the adoption yet");
            return;
        }
        let newest = answers
            .iter()
            .filter_map(|(id, c)| c.map(|c| (c, id.clone())))
            .max_by_key(|(c, _)| *c);
        let found = match newest {
            Some((rev, holder)) => match self.fetch_from(svc, &holder, rev).await {
                Some(state) => Some(state),
                None => {
                    tracing::warn!(term, node = %holder, %rev, "shared config: cannot fetch the newest committed state, retrying");
                    return;
                }
            },
            None => None,
        };
        let config = svc.inner.store.config();
        let mut state = match found {
            Some(s) => s,
            None => {
                let Some(own) = config.cluster.as_ref() else {
                    return;
                };
                if !own.shares_config() {
                    // Nothing is shared and nothing ever was: nothing to write.
                    writer.term = Some(term);
                    writer.base = None;
                    self.publish(|p| p.committed = None);
                    return;
                }
                // Bootstrap: the first controller seeds the documents from its own config.
                let pieces = shared::node_pieces(own, &own.id).unwrap_or_default();
                tracing::info!(
                    term,
                    "shared config: seeding the first revision from this node's config"
                );
                SharedState {
                    rev: SharedRev::default(),
                    controller: self.inner.own_id.clone(),
                    actor: None,
                    manifest: Manifest::of(own),
                    docs: shared::extract(&config, &pieces),
                }
            }
        };
        state.rev = SharedRev {
            term,
            seq: writer.next_seq,
        };
        writer.next_seq += 1;
        state.controller.clone_from(&self.inner.own_id);
        match self.replicate(svc, &state).await {
            Outcome::Acked => {
                tracing::info!(term, rev = %state.rev, "shared config adopted");
                let state = Arc::new(state);
                writer.term = Some(term);
                writer.base = Some(Arc::clone(&state));
                self.publish(|p| p.committed = Some(state));
            }
            outcome => {
                tracing::debug!(
                    term,
                    ?outcome,
                    "shared config: the adoption write did not reach a majority, retrying"
                );
            }
        }
    }

    async fn fetch_from(
        &self,
        svc: &ClusterService,
        holder: &str,
        rev: SharedRev,
    ) -> Option<SharedState> {
        if holder == self.inner.own_id {
            let files = self.inner.files.clone();
            return tokio::task::spawn_blocking(move || files.read_state(rev))
                .await
                .ok()?
                .ok();
        }
        let answer = self
            .ask(svc, holder, "fetch", &RevBody { rev }, FETCH_LIMIT)
            .await?;
        if !answer.ok || answer.rev != Some(rev) {
            return None;
        }
        open_state(svc, rev, answer.payload.as_deref()?)
    }

    /// Writes a change of shared config (`before` -> `after`, validated) as the next revision.
    /// Called by the mutation itself, under the config store's lock, so the local write
    /// follows only an acknowledged revision.
    async fn write_change(
        &self,
        svc: &ClusterService,
        after: &Config,
        actor: Option<String>,
    ) -> Result<SharedRev, MutationError> {
        let mut writer = self.inner.writer.lock().await;
        let term = svc.controller().controller_term();
        if term.is_none() || writer.term != term {
            return Err(not_ready());
        }
        let term = term.unwrap_or_default();
        let base_rev = writer.base.as_ref().map(|b| b.rev);
        if base_rev.is_some() && self.published().applied != base_rev {
            // The controller's own config is not in step with the shared state yet.
            return Err(not_ready());
        }
        let Some(cluster) = after.cluster.as_ref() else {
            return Err(not_ready());
        };
        let own = shared::node_pieces(cluster, &cluster.id).map_err(|e| {
            MutationError::Invalid(
                e.into_iter()
                    .map(|message| gammity_config::ConfigProblem {
                        path: "cluster.groups".to_owned(),
                        message,
                        line: None,
                        column: None,
                    })
                    .collect(),
            )
        })?;
        let previous = writer
            .base
            .as_ref()
            .map(|b| b.docs.clone())
            .unwrap_or_default();
        let docs = shared::rebuild(&previous, after, &own, &shared::all_pieces(cluster));
        let state = SharedState {
            rev: SharedRev {
                term,
                seq: writer.next_seq,
            },
            controller: self.inner.own_id.clone(),
            actor,
            manifest: Manifest::of(cluster),
            docs,
        };
        writer.next_seq += 1;
        match self.replicate(svc, &state).await {
            Outcome::Acked => {
                let rev = state.rev;
                let state = Arc::new(state);
                writer.base = Some(Arc::clone(&state));
                self.publish(|p| p.committed = Some(state));
                Ok(rev)
            }
            Outcome::Failed => Err(MutationError::rejected(
                503,
                "shared_write_failed",
                "the change of shared config did not reach a majority of the controller candidates; nothing was changed",
            )),
            Outcome::Unknown => Err(MutationError::rejected(
                503,
                "shared_write_unknown",
                "the change of shared config reached some controller candidates but not a majority; whether it takes effect is decided when the cluster settles: reload and check",
            )),
        }
    }

    /// Checks a change of this node's config (`before` -> `after`) against the shared
    /// config: a change of local parts passes (`Ok(None)`); a change of shared parts is
    /// refused on a node that is not the controller, and written to a majority of the
    /// candidates on the controller (`Ok(Some(revision))`). Blocking (call it from the
    /// blocking pool, as the mutation does).
    pub fn gate(
        &self,
        svc: &ClusterService,
        before: &Config,
        after: &Config,
        actor: Option<String>,
    ) -> Result<Option<SharedRev>, MutationError> {
        if !shared::touches_shared(before, after) {
            return Ok(None);
        }
        if svc.controller().controller_term().is_none() {
            let (id, _) = svc.controller_urls();
            return Err(MutationError::rejected(
                409,
                "not_controller",
                match id {
                    Some(id) => format!(
                        "this node is not the cluster controller: change shared config on the controller ({id})"
                    ),
                    None => "this node is not the cluster controller and there is no controller right now: change shared config on the controller once there is one".to_owned(),
                },
            ));
        }
        // The result must validate for the controller itself before anything is stored.
        gammity_config::load::finish(after.clone())
            .map_err(|e| MutationError::Invalid(gammity_config::ConfigProblem::from_error(&e)))?;
        let handle = tokio::runtime::Handle::current();
        handle
            .block_on(self.write_change(svc, after, actor))
            .map(Some)
    }

    /// Records that the controller's own write of revision `rev` landed as local config
    /// `revision` (its config holds the state by construction).
    pub fn mark_applied(&self, rev: SharedRev, revision: Revision) {
        self.publish(|p| {
            if p.committed.as_ref().is_some_and(|s| s.rev == rev) {
                p.applied = Some(rev);
                p.checked = Some(revision);
                p.refused = None;
                p.reported = None;
            }
        });
    }

    /// For a restore on a node that is not the controller: the restored config keeps the
    /// shared parts this node applied (only local keys are restored).
    pub fn keep_shared(
        &self,
        svc: &ClusterService,
        config: &mut Config,
    ) -> Result<(), MutationError> {
        if svc.controller().controller_term().is_some() {
            return Ok(());
        }
        let Some(state) = self.applied_state() else {
            return Ok(());
        };
        if config.cluster.as_ref().is_none_or(|c| c.id != svc.id()) {
            return Ok(());
        }
        *config = shared::overlay(config, &state.manifest, &state.docs).map_err(|e| {
            MutationError::Invalid(
                e.into_iter()
                    .map(|message| gammity_config::ConfigProblem {
                        path: String::new(),
                        message,
                        line: None,
                        column: None,
                    })
                    .collect(),
            )
        })?;
        Ok(())
    }

    // ---- every node ------------------------------------------------------------------

    /// One round: adopt when this node became controller, then apply the newest state.
    pub async fn step(&self, svc: &ClusterService, api: &ApiState) {
        match svc.controller().controller_term() {
            Some(term) => self.adopt(svc, term).await,
            None => {
                let mut writer = self.inner.writer.lock().await;
                if writer.term.is_some() {
                    writer.term = None;
                    drop(writer);
                    self.publish(|p| p.committed = None);
                }
            }
        }
        self.apply(svc, api).await;
    }

    /// The newest state this node should run: its own committed one on the controller, else
    /// the one the controller names (fetched when it is new).
    async fn target(&self, svc: &ClusterService) -> Option<Arc<SharedState>> {
        let published = self.published();
        if svc.controller().controller_term().is_some() {
            return published.committed;
        }
        let controller = svc.controller().info().id?;
        let named = svc
            .view()
            .peer(&controller)?
            .status
            .as_ref()?
            .shared
            .committed?;
        if let Some(have) = &published.fetched
            && have.rev >= named
        {
            return Some(Arc::clone(have));
        }
        if published.applied.is_some_and(|a| a > named) {
            // An older revision than the one applied: a stale belief.
            return published.fetched;
        }
        let cluster = svc.current();
        let url = cluster.node(&controller)?.url.clone();
        let path = format!("{PREFIX}/shared");
        let call = svc.call(&controller, &url, &path, FETCH_LIMIT, CALL_TIMEOUT);
        let answer = match svc.client().get_json::<VoteAnswer>(&call).await {
            Ok((a, _)) => a,
            Err(e) => {
                tracing::debug!(node = %controller, "shared config fetch failed: {e:?}");
                return published.fetched;
            }
        };
        let rev = answer.rev?;
        let state = open_state(svc, rev, answer.payload.as_deref()?)?;
        if state.controller != controller || rev < named {
            return published.fetched;
        }
        let state = Arc::new(state);
        self.publish(|p| p.fetched = Some(Arc::clone(&state)));
        Some(state)
    }

    async fn apply(&self, svc: &ClusterService, api: &ApiState) {
        let Some(state) = self.target(svc).await else {
            return;
        };
        let store = svc.inner.store.clone();
        let local = store.revision();
        let published = self.published();
        if published.applied == Some(state.rev) && published.checked.as_ref() == Some(&local) {
            return;
        }
        if published
            .refused
            .as_ref()
            .is_some_and(|(r, _)| *r == state.rev)
            && published.checked.as_ref() == Some(&local)
        {
            return;
        }
        let actor = format!("cluster:{}", state.controller);
        let task_state = Arc::clone(&state);
        let task_store = store.clone();
        let result = tokio::task::spawn_blocking(move || {
            let snapshot = task_store.snapshot();
            let next = shared::overlay(&snapshot.config, &task_state.manifest, &task_state.docs)
                .map_err(ApplyError::Refused)?;
            if next == *snapshot.config {
                return Ok((snapshot.revision.clone(), None));
            }
            if let Err(e) = gammity_config::load::finish(next.clone()) {
                return Err(ApplyError::Refused(
                    gammity_config::ConfigProblem::from_error(&e)
                        .into_iter()
                        .map(|p| p.to_string())
                        .collect(),
                ));
            }
            let meta = MutationMeta {
                actor: Some(actor),
                source: VersionSource::Cluster,
                shared: SharedTag::of(task_state.rev.to_string()),
            };
            match task_store.apply_mutation_as(&meta, snapshot.revision.as_str(), move |c| {
                *c = next;
                Ok(())
            }) {
                Ok(applied) => Ok((applied.revision.clone(), Some(applied))),
                Err(MutationError::Conflict { .. }) => Err(ApplyError::Retry),
                Err(MutationError::Invalid(problems)) => Err(ApplyError::Refused(
                    problems.iter().map(ToString::to_string).collect(),
                )),
                Err(e) => Err(ApplyError::Refused(vec![e.to_string()])),
            }
        })
        .await;
        match result {
            Ok(Ok((revision, applied))) => {
                if let Some(applied) = applied {
                    tracing::info!(rev = %state.rev, controller = %state.controller, revision = %applied.revision, "shared config applied");
                    api.audit().cluster_change(
                        &state.controller,
                        state.actor.as_deref(),
                        &state.rev.to_string(),
                        applied.before,
                        applied.after,
                        applied.base.short(),
                        applied.revision.short(),
                    );
                }
                let was_refused = published.refused.is_some();
                self.publish(|p| {
                    p.applied = Some(state.rev);
                    p.checked = Some(revision);
                    p.refused = None;
                    p.reported = None;
                });
                if was_refused {
                    tracing::info!(rev = %state.rev, "shared config in sync again");
                }
            }
            Ok(Err(ApplyError::Retry)) | Err(_) => {}
            Ok(Err(ApplyError::Refused(problems))) => {
                let report = published.reported != Some(state.rev);
                self.publish(|p| {
                    p.refused = Some((state.rev, problems.clone()));
                    p.checked = Some(local.clone());
                    if report {
                        p.reported = Some(state.rev);
                    }
                });
                if report {
                    tracing::warn!(
                        rev = %state.rev,
                        problems = problems.len(),
                        first = problems.first().map_or("", String::as_str),
                        "the shared config does not validate on this node; it keeps its last good config (config_out_of_sync)"
                    );
                    api.runtime().events().send(StreamEvent {
                        stream: StreamId::new(""),
                        kind: StreamEventKind::ClusterConfigOutOfSync,
                        input: Some(state.rev.to_string()),
                        from: Some(state.controller.clone()),
                        reason: problems.join("; "),
                        at_ms: now_ms(),
                        switch: None,
                    });
                }
            }
        }
    }

    /// Whether the voter files could not be read.
    #[must_use]
    pub fn storage_error(&self) -> Option<&str> {
        self.inner.voter_error.as_deref()
    }

    /// The documents and the manifest this node applied, with the secrets redacted (for
    /// `GET /api/v1/cluster/shared`).
    #[must_use]
    pub fn view(&self) -> Option<serde_json::Value> {
        let state = self
            .applied_state()
            .or_else(|| self.published().committed)?;
        let mut docs = serde_json::to_value(&state.docs).unwrap_or_default();
        if let serde_json::Value::Object(scopes) = &mut docs {
            for doc in scopes.values_mut() {
                if let serde_json::Value::Object(pieces) = doc {
                    let mut redacted = BTreeMap::new();
                    for (key, value) in pieces.iter() {
                        let section = key.split(['.', ':', '!']).next().unwrap_or(key).to_owned();
                        let mut wrapped = serde_json::json!({ section.clone(): value });
                        crate::convert::redact_config(&mut wrapped);
                        redacted.insert(key.clone(), wrapped[&section].clone());
                    }
                    *pieces = redacted.into_iter().collect();
                }
            }
        }
        Some(serde_json::json!({
            "rev": state.rev,
            "controller": state.controller,
            "actor": state.actor,
            "manifest": state.manifest,
            "docs": docs,
        }))
    }
}

enum ApplyError {
    Refused(Vec<String>),
    Retry,
}

fn not_ready() -> MutationError {
    MutationError::rejected(
        503,
        "shared_not_ready",
        "this node just became controller and is still taking over the shared config; try again in a moment",
    )
}

/// The sealed state as hex.
fn seal_state(svc: &ClusterService, state: &SharedState) -> Option<String> {
    let json = serde_json::to_vec(state).ok()?;
    let sealed = svc
        .sealer()
        .seal(&json, &state.rev.seal_kind(), state.rev.generation())
        .ok()?;
    Some(hex(&sealed))
}

/// Opens a sealed state of revision `rev`; `None` when it is not a valid state of that
/// revision.
fn open_state(svc: &ClusterService, rev: SharedRev, payload: &str) -> Option<SharedState> {
    let sealed = unhex(payload)?;
    let json = svc
        .sealer()
        .open(&sealed, &rev.seal_kind(), rev.generation())
        .ok()?;
    let state: SharedState = serde_json::from_slice(&json).ok()?;
    (state.rev == rev).then_some(state)
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let digit = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    text.as_bytes()
        .chunks(2)
        .map(|pair| Some(digit(pair[0])? << 4 | digit(pair[1])?))
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips() {
        let bytes: Vec<u8> = (0..=255).collect();
        assert_eq!(unhex(&hex(&bytes)).unwrap(), bytes);
        assert!(unhex("abc").is_none());
        assert!(unhex("zz").is_none());
    }
}
