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
use super::shared_store::{
    Refusal, SharedFiles, SharedRev, SharedState, Voter, admit, candidates_fingerprint, is_majority,
};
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
    /// The fingerprint of the controller's candidate list.
    pub candidates: String,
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
    /// The fingerprint of the controller's candidate list.
    pub candidates: String,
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

    /// The state the dashboard shows: the one this node applied, else the controller's
    /// committed one.
    #[must_use]
    pub fn shown_state(&self) -> Option<Arc<SharedState>> {
        self.applied_state().or_else(|| self.published().committed)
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

    /// Whether this candidate hears a message of `term` from `sender` at all (see
    /// [`admit`]); a node that is not a candidate stores nothing.
    async fn hear(
        &self,
        svc: &ClusterService,
        sender: &str,
        term: u64,
        fingerprint: Option<&str>,
    ) -> Result<(), Refusal> {
        let candidates = settings_of(&svc.current()).candidates;
        if !candidates.iter().any(|c| *c == self.inner.own_id) {
            return Err(Refusal::NotCandidate);
        }
        let known = svc.controller().known_term().await;
        admit(sender, term, fingerprint, &candidates, known)
    }

    /// A put of `sender`: `state` is opened and stored.
    pub async fn on_put(&self, svc: &ClusterService, sender: &str, body: PutBody) -> VoteAnswer {
        if let Err(r) = self
            .hear(svc, sender, body.rev.term, Some(&body.candidates))
            .await
        {
            return VoteAnswer::refused(r);
        }
        let Some(state) = open_state(svc, body.rev, &body.payload) else {
            return VoteAnswer {
                ok: false,
                reason: Some("invalid".to_owned()),
                ..VoteAnswer::default()
            };
        };
        let rev = state.rev;
        match self.vote(Some(state), |v| v.on_put(rev, sender)).await {
            Ok(()) => VoteAnswer::ok(),
            Err(r) => VoteAnswer::refused(r),
        }
    }

    /// A commit of `sender`.
    pub async fn on_commit(
        &self,
        svc: &ClusterService,
        sender: &str,
        body: &RevBody,
    ) -> VoteAnswer {
        if let Err(r) = self.hear(svc, sender, body.rev.term, None).await {
            return VoteAnswer::refused(r);
        }
        match self.vote(None, |v| v.on_commit(body.rev, sender)).await {
            Ok(()) => VoteAnswer::ok(),
            Err(r) => VoteAnswer::refused(r),
        }
    }

    /// An adopt of `sender`.
    pub async fn on_adopt(
        &self,
        svc: &ClusterService,
        sender: &str,
        body: &AdoptBody,
    ) -> VoteAnswer {
        if let Err(r) = self
            .hear(svc, sender, body.term, Some(&body.candidates))
            .await
        {
            return VoteAnswer::refused(r);
        }
        match self.vote(None, |v| v.on_adopt(body.term, sender)).await {
            Ok(committed) => VoteAnswer {
                ok: true,
                committed,
                ..VoteAnswer::default()
            },
            Err(r) => VoteAnswer::refused(r),
        }
    }

    /// A fetch of a revision this candidate holds (for a candidate that adopts).
    pub async fn on_fetch(&self, svc: &ClusterService, sender: &str, body: &RevBody) -> VoteAnswer {
        if let Err(r) = self.hear(svc, sender, 0, None).await {
            return VoteAnswer::refused(r);
        }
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
        let fingerprint = candidates_fingerprint(&candidates);
        let fingerprint = &fingerprint;
        let n = candidates.len();
        let Some(payload) = seal_state(svc, state) else {
            return Outcome::Failed;
        };
        let rev = state.rev;
        let puts = candidates.iter().map(|id| {
            let payload = payload.clone();
            async move {
                let ok = if *id == self.inner.own_id {
                    self.vote(Some(state.clone()), |v| v.on_put(rev, &self.inner.own_id))
                        .await
                        .is_ok()
                } else {
                    let body = PutBody {
                        rev,
                        payload,
                        candidates: fingerprint.clone(),
                    };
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
                self.vote(None, |v| v.on_commit(rev, &self.inner.own_id))
                    .await
                    .is_ok()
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
        let fingerprint = candidates_fingerprint(&candidates);
        let fingerprint = &fingerprint;
        let asks = candidates.iter().map(|id| async move {
            let answer = if *id == self.inner.own_id {
                self.vote(None, |v| v.on_adopt(term, &self.inner.own_id))
                    .await
                    .ok()
            } else {
                let body = AdoptBody {
                    term,
                    candidates: fingerprint.clone(),
                };
                self.ask(svc, id, "adopt", &body, 4096)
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
                    docs: shared::rebuild(
                        &shared::Docs::new(),
                        &config,
                        &pieces,
                        &shared::all_pieces(own),
                    ),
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

    /// Writes a change of shared config (`after`, validated) as the next revision on top of
    /// the acknowledged state `base` (the one [`SharedConfig::prepare`] brought the controller
    /// in step with). Called by the mutation itself, under the config store's lock, so the
    /// local write follows only an acknowledged revision.
    async fn write_change(
        &self,
        svc: &ClusterService,
        after: &Config,
        actor: Option<String>,
        base: Option<SharedRev>,
    ) -> Result<SharedRev, MutationError> {
        let mut writer = self.inner.writer.lock().await;
        let term = svc.controller().controller_term();
        if term.is_none() || writer.term != term {
            return Err(not_ready());
        }
        let term = term.unwrap_or_default();
        if writer.base.as_ref().map(|b| b.rev) != base {
            // A new term took over in between: the change was prepared on another state.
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

    /// Brings `config` (the controller's running config, about to be changed) in step with
    /// the acknowledged shared state before the change is made: when the controller has not
    /// applied that state yet, or refused it (it does not validate here), the change is made
    /// on top of it, so a change that fixes the problem goes through and nothing written later
    /// can undo the state. Returns the state's revision (`None` on a node that is not the
    /// controller, or without a state) and whether `config` was changed. Blocking.
    pub fn prepare(
        &self,
        svc: &ClusterService,
        config: &mut Config,
    ) -> Result<Prepared, MutationError> {
        if svc.controller().controller_term().is_none() {
            return Ok(Prepared::default());
        }
        let Some(base) = self.published().committed else {
            return Ok(Prepared::default());
        };
        let next = shared::overlay(config, &base.manifest, &base.docs)
            .map_err(|problems| base_refused(base.rev, &problems))?;
        let caught_up = next != *config;
        if caught_up {
            *config = next;
        }
        Ok(Prepared {
            base: Some(base.rev),
            caught_up,
            state: Some(base),
        })
    }

    /// Checks a change of this node's config (`before` -> `after`) against the shared
    /// config: a change of local parts passes (`Ok(None)`); a change of shared parts is
    /// refused on a node that is not the controller, and written to a majority of the
    /// candidates on the controller (`Ok(Some(revision))`) after it passed every check the
    /// local write makes (validation, placeholders, load-back), so a change that is reported
    /// failed never takes effect elsewhere. Blocking (call it from the blocking pool, as the
    /// mutation does).
    pub fn gate(
        &self,
        svc: &ClusterService,
        before: &Config,
        after: &mut Config,
        actor: Option<String>,
        prepared: &Prepared,
    ) -> Result<Option<SharedRev>, MutationError> {
        if prepared.caught_up
            && let Some(state) = &prepared.state
        {
            // A change made from a view without the shared state (a whole `PUT /config`)
            // keeps the state in every shared part it did not change.
            *after = shared::refresh_untouched(before, after, &state.manifest, &state.docs)
                .map_err(|problems| base_refused(state.rev, &problems))?;
        }
        if !prepared.caught_up && !shared::touches_shared(before, after) {
            return Ok(None);
        }
        if svc.controller().controller_term().is_none() {
            return Err(not_controller(svc));
        }
        // The result must validate for the controller itself, and pass the checks of the local
        // write, before anything is stored.
        let loaded = gammity_config::load::finish(after.clone()).map_err(|e| {
            let problems = gammity_config::ConfigProblem::from_error(&e);
            match (prepared.caught_up, prepared.base) {
                (true, Some(rev)) => base_refused(
                    rev,
                    &problems.iter().map(ToString::to_string).collect::<Vec<_>>(),
                ),
                _ => MutationError::Invalid(problems),
            }
        })?;
        gammity_config::store::check_writable(&loaded.config)?;
        let view = svc.view();
        let peers: Vec<(String, Option<String>)> = view
            .peers()
            .map(|(id, p)| (id.clone(), known_protocol(p)))
            .collect();
        inline_version_gate(before, &loaded.config, &peers).map_err(MutationError::Invalid)?;
        node_policy_gate(before, &loaded.config, &peers).map_err(MutationError::Invalid)?;
        let handle = tokio::runtime::Handle::current();
        handle
            .block_on(self.write_change(svc, &loaded.config, actor, prepared.base))
            .map(Some)
    }

    /// Checks a change of this node's config document against the shared config: on a node
    /// that is not the controller, a change of a shared part as it is written (a default
    /// written down in it, which leaves the parsed config as it was) is refused like any change
    /// of shared config. Pins in shared parts live on the controller: the documents it
    /// distributes carry the parsed values.
    pub fn gate_document(
        svc: &ClusterService,
        before: &Config,
        after: &Config,
        before_doc: &serde_json::Value,
        after_doc: &serde_json::Value,
    ) -> Result<(), MutationError> {
        if svc.controller().controller_term().is_some()
            || !shared::touches_shared_document(before, after, before_doc, after_doc)
        {
            return Ok(());
        }
        Err(not_controller(svc))
    }

    /// For a restore on a node that is not the controller: the shared parts of the document
    /// stay as they are written in `before_doc` (the document the restore replaces), so a
    /// restore never changes them, not even in form. On the controller it changes nothing.
    pub fn keep_shared_document(
        svc: &ClusterService,
        before_doc: &serde_json::Value,
        draft: &mut gammity_config::Draft,
    ) -> Result<(), MutationError> {
        if svc.controller().controller_term().is_some() {
            return Ok(());
        }
        let pieces = shared::pieces_of(draft.config());
        if pieces.is_empty() {
            return Ok(());
        }
        let docs = shared::extract_document(before_doc, &pieces);
        draft.edit_document_raw(|doc| {
            shared::overlay_json(doc, &pieces, &docs).map_err(invalid_messages)
        })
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

    /// For a restore on a node that is not the controller: the restored `config` keeps the
    /// shared parts of `before` (the running config the restore replaces), so only local keys
    /// are restored. On the controller (or without shared config) it changes nothing.
    pub fn keep_shared(
        svc: &ClusterService,
        before: &Config,
        config: &mut Config,
    ) -> Result<(), MutationError> {
        if svc.controller().controller_term().is_some() {
            return Ok(());
        }
        let Some(cluster) = before.cluster.as_ref().filter(|c| c.id == svc.id()) else {
            return Ok(());
        };
        if !cluster.shares_config() || config.cluster.as_ref().is_none_or(|c| c.id != svc.id()) {
            return Ok(());
        }
        let problems = |e: Vec<String>| {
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
        };
        let pieces = shared::node_pieces(cluster, &cluster.id).map_err(problems)?;
        let docs = shared::extract(before, &pieces);
        *config = shared::overlay(config, &Manifest::of(cluster), &docs).map_err(problems)?;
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
            // The shared parts take the form of the documents: no value written down locally
            // stays inside a shared part.
            let pieces = shared::pieces_of(&next);
            let canonical = shared::extract(&next, &pieces);
            match task_store.apply_draft_as(&meta, snapshot.revision.as_str(), move |d| {
                **d = next;
                d.edit_document_raw(|doc| {
                    shared::overlay_json(doc, &pieces, &canonical).map_err(invalid_messages)
                })
            }) {
                Ok(applied) => Ok((applied.revision.clone(), Some(applied))),
                Err(MutationError::Conflict { .. }) => Err(ApplyError::Retry),
                // The file could not be written (a full disk, a read-only directory): the
                // document is fine, so it is tried again rather than refused.
                Err(MutationError::Io(e)) => {
                    tracing::debug!("cannot write the shared config to the config file yet: {e}");
                    Err(ApplyError::Retry)
                }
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
                        reason = %out_of_sync_reason(&problems),
                        "the shared config does not validate on this node; it keeps its last good config (config_out_of_sync)"
                    );
                    api.runtime().events().send(StreamEvent {
                        stream: StreamId::new(""),
                        kind: StreamEventKind::ClusterConfigOutOfSync,
                        input: Some(state.rev.to_string()),
                        from: Some(state.controller.clone()),
                        reason: out_of_sync_reason(&problems),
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
        let state = self.shown_state()?;
        let mut docs = serde_json::to_value(&state.docs).unwrap_or_default();
        if let serde_json::Value::Object(scopes) = &mut docs {
            for doc in scopes.values_mut() {
                if let serde_json::Value::Object(pieces) = doc {
                    let mut redacted = BTreeMap::new();
                    for (key, value) in pieces.iter() {
                        let section = key.split(['.', ':', '!']).next().unwrap_or(key).to_owned();
                        // Redacted as a config fragment, so secrets are found by their paths:
                        // `{ "epg": { "sources": [...] } }` for the piece `epg.sources`.
                        let sub = key
                            .split_once('.')
                            .filter(|(s, _)| !s.contains([':', '!']))
                            .map(|(_, k)| k.to_owned());
                        let mut wrapped = match &sub {
                            Some(k) => serde_json::json!({ section.clone(): { k.clone(): value } }),
                            None => serde_json::json!({ section.clone(): value }),
                        };
                        crate::convert::redact_config(&mut wrapped);
                        let shown = match &sub {
                            Some(k) => wrapped[&section][k].clone(),
                            None => wrapped[&section].clone(),
                        };
                        redacted.insert(key.clone(), shown);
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

/// The reason of a `cluster_config_out_of_sync` event: how many problems and their config
/// paths, never the messages (they can quote values of the config, and events leave the
/// server through the alert exporters). The messages are in the node's cluster status.
fn out_of_sync_reason(problems: &[String]) -> String {
    let paths: Vec<&str> = problems
        .iter()
        .filter_map(|p| p.split_once(": ").map(|(path, _)| path))
        .filter(|p| !p.is_empty() && !p.contains(' '))
        .collect();
    let mut reason = format!(
        "the shared config does not validate on this node ({} problem{})",
        problems.len(),
        if problems.len() == 1 { "" } else { "s" }
    );
    if !paths.is_empty() {
        reason.push_str(" at ");
        reason.push_str(&paths.join(", "));
    }
    reason.push_str("; see GET /api/v1/cluster/shared on the node");
    reason
}

/// What [`SharedConfig::prepare`] did.
#[derive(Debug, Clone, Default)]
pub struct Prepared {
    /// The acknowledged state the change is made on (controller only).
    pub base: Option<SharedRev>,
    /// The controller's config was not in step with it and was brought in step.
    pub caught_up: bool,
    /// The state itself.
    pub state: Option<Arc<SharedState>>,
}

/// `422 shared_base_refused`: the controller's config does not validate with the shared
/// state it is in step with; the change must fix that.
fn base_refused(rev: SharedRev, problems: &[String]) -> MutationError {
    MutationError::rejected(
        422,
        "shared_base_refused",
        format!(
            "this controller does not accept shared revision {rev} with its own config: {}; a change here must fix that (or change the shared config so that it does)",
            problems.join("; ")
        ),
    )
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

/// `409 not_controller` for a change of shared config on a node that is not the controller.
fn not_controller(svc: &ClusterService) -> MutationError {
    let (id, _) = svc.controller_urls();
    MutationError::rejected(
        409,
        "not_controller",
        match id {
            Some(id) => format!(
                "this node is not the cluster controller: change shared config on the controller ({id})"
            ),
            None => "this node is not the cluster controller and there is no controller right now: change shared config on the controller once there is one".to_owned(),
        },
    )
}

/// The cluster protocol a peer runs as far as it is known for certain: the version in its
/// last status while it answers. A node that never answered, is down or refuses our key may
/// have been replaced by another build meanwhile, so its protocol is unknown (`None`).
fn known_protocol(p: &super::view::PeerView) -> Option<String> {
    use crate::dto::NodeState;
    match p.state {
        NodeState::Down | NodeState::Unauthorized => None,
        _ => p.status.as_ref().map(|s| s.protocol.clone()),
    }
}

/// The version gate of inline transcoding (AD-75): a change of shared config that brings in
/// one of the keys of inline transcoding is refused while a node of the cluster (`peers`: id
/// and the protocol version its status reports, `None` when it is not known) may run a build
/// that does not know them. The keys are `streams[].transcode` (also a disabled one, and with
/// it `transcode.fallback`), `outputs[].rendition` and `settings.transcoding.separate_streams`:
/// a 1.0 node refuses a document with an unknown field as a whole (`deny_unknown_fields`), and
/// nodes that lower differently would disagree on the jobs. The gate fails closed: a node whose
/// protocol is not known (no status yet, down) counts as old. Changes that leave those keys as
/// they are pass, so an old node that joins later does not block unrelated changes.
pub fn inline_version_gate(
    before: &Config,
    after: &Config,
    peers: &[(String, Option<String>)],
) -> Result<(), Vec<gammity_config::ConfigProblem>> {
    let old = older_than(peers, super::view::supports_inline_transcoding);
    if old.is_empty() {
        return Ok(());
    }
    let message = |what: &str| {
        format!(
            "{}, or transcode with a separate transcoder (transcoders[])",
            not_every_node(what, &old)
        )
    };
    let problem = |path: String, what: &str| gammity_config::ConfigProblem {
        path,
        message: message(what),
        line: None,
        column: None,
    };
    let mut problems = Vec::new();
    for (i, s) in after.streams.iter().enumerate() {
        let prior = before.stream(&s.id);
        if prior == Some(s) {
            continue;
        }
        if s.transcode.is_some() && prior.and_then(|p| p.transcode.as_ref()) != s.transcode.as_ref()
        {
            problems.push(problem(
                format!("streams[{i}].transcode"),
                "a stream that is transcoded inline",
            ));
        }
        for (oi, o) in s.outputs.iter().enumerate() {
            let Some(rendition) = o.rendition_setting() else {
                continue;
            };
            let unchanged = prior
                .and_then(|p| p.outputs.iter().find(|po| po.id() == o.id()))
                .is_some_and(|po| po.rendition_setting() == Some(rendition));
            if !unchanged {
                problems.push(problem(
                    format!("streams[{i}].outputs[{oi}].rendition"),
                    "an output bound to a rendition",
                ));
            }
        }
    }
    if after.settings.transcoding.separate_streams && !before.settings.transcoding.separate_streams
    {
        problems.push(problem(
            "settings.transcoding.separate_streams".to_owned(),
            "the setting separate_streams",
        ));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}

/// The peers (id and the protocol version its status reports, `None` when it is not known)
/// that may run a build without a feature `supports` says a protocol has, for people. A node
/// whose protocol is not known counts as old.
fn older_than(peers: &[(String, Option<String>)], supports: fn(&str) -> bool) -> Vec<String> {
    peers
        .iter()
        .filter(|(_, protocol)| !protocol.as_deref().is_some_and(supports))
        .map(|(id, protocol)| match protocol {
            Some(protocol) => format!("{id} (cluster protocol {protocol})"),
            None => format!("{id} (cluster protocol not known: no answer)"),
        })
        .collect()
}

/// The message of a version gate.
fn not_every_node(what: &str, old: &[String]) -> String {
    format!(
        "not every node of the cluster can run {what} yet: {} may run an older gammity; \
         update every node first (and wait until each answers)",
        old.join(", ")
    )
}

/// The version gate of node-level sharing (AD-N15): a change of shared config that brings in
/// a node policy (`cluster.nodes[].sync`, `.dvr` or `.transcoding`, the same keys of a neighbor
/// node) or
/// `own` (of the
/// cluster or a group), or changes one, is refused while a node of the cluster may run a
/// build before cluster protocol 1.2: such a node ignores the policies of the manifest (it
/// would take what it should not) and refuses a document with `own` as a whole. Fails closed
/// like the inline gate; removing a policy passes.
pub fn node_policy_gate(
    before: &Config,
    after: &Config,
    peers: &[(String, Option<String>)],
) -> Result<(), Vec<gammity_config::ConfigProblem>> {
    let (Some(b), Some(a)) = (before.cluster.as_ref(), after.cluster.as_ref()) else {
        return Ok(());
    };
    let old = older_than(peers, super::view::supports_node_policy);
    if old.is_empty() {
        return Ok(());
    }
    let problem = |path: String, what: &str| gammity_config::ConfigProblem {
        path,
        message: not_every_node(what, &old),
        line: None,
        column: None,
    };
    let own = |sync: Option<&gammity_config::model::ClusterSync>| {
        sync.map(|s| s.own.clone()).unwrap_or_default()
    };
    let mut problems = Vec::new();
    if !own(a.sync.as_ref()).is_empty() && own(a.sync.as_ref()) != own(b.sync.as_ref()) {
        problems.push(problem(
            "cluster.sync.own".to_owned(),
            "fields of shared streams that each node keeps for itself (own)",
        ));
    }
    for (i, g) in a.groups.iter().enumerate() {
        let prior = b
            .groups
            .iter()
            .find(|p| p.id == g.id)
            .and_then(|p| p.sync.as_ref());
        if !own(g.sync.as_ref()).is_empty() && own(g.sync.as_ref()) != own(prior) {
            problems.push(problem(
                format!("cluster.groups[{i}].sync.own"),
                "fields of shared streams that each node keeps for itself (own)",
            ));
        }
    }
    for (j, n) in a.nodes.iter().enumerate() {
        let at = || {
            n.node.made().map_or_else(
                || format!("cluster.nodes[{j}]"),
                gammity_config::model::Made::path,
            )
        };
        let prior = b.node(&n.id);
        if n.sync.is_some() && prior.and_then(|p| p.sync.as_ref()) != n.sync.as_ref() {
            problems.push(problem(
                format!("{}.sync", at()),
                "a node that takes less of the shared config (sync of a node)",
            ));
        }
        // A DVR policy fails closed the same way (AD-N11): an older node would record, keep
        // and copy what the policy says it must not.
        if n.dvr.is_some() && prior.and_then(|p| p.dvr.as_ref()) != n.dvr.as_ref() {
            problems.push(problem(
                format!("{}.dvr", at()),
                "a DVR policy of a node (dvr of a node)",
            ));
        }
        // So does a transcoding policy (AD-N13): an older node would run the profile's
        // settings, which the policy says are too heavy for it.
        if n.transcoding.is_some()
            && prior.and_then(|p| p.transcoding.as_ref()) != n.transcoding.as_ref()
        {
            problems.push(problem(
                format!("{}.transcoding", at()),
                "a transcoding policy of a node (transcoding of a node)",
            ));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}

/// Messages for people as an invalid change.
fn invalid_messages(messages: Vec<String>) -> MutationError {
    MutationError::Invalid(
        messages
            .into_iter()
            .map(|message| gammity_config::ConfigProblem {
                path: String::new(),
                message,
                line: None,
                column: None,
            })
            .collect(),
    )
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

    fn config(transcoded: bool, name: &str) -> Config {
        let transcode = if transcoded {
            r#", "transcode": { "renditions": [ { "id": "hd", "video": { "codec": "h264", "height": 720 } } ] }"#
        } else {
            ""
        };
        gammity_config::parse_str(&format!(
            r#"{{ "version": 1, "streams": [
                {{ "id": "other", "name": "{name}", "inputs": [ {{ "id": "i", "type": "udp", "address": "239.255.0.2" }} ] }},
                {{ "id": "tv", "inputs": [ {{ "id": "i", "type": "udp", "address": "239.255.0.1" }} ]{transcode} }} ] }}"#
        ))
        .unwrap()
    }

    #[test]
    fn an_inline_stream_waits_until_every_node_lowers_it() {
        let plain = config(false, "a");
        let inline = config(true, "a");
        let new = [("b".to_owned(), Some("1.1".to_owned()))];
        let mixed = [
            ("b".to_owned(), Some("1.1".to_owned())),
            ("c".to_owned(), Some("1.0".to_owned())),
        ];
        // Every node lowers inline transcoding: the stream may be transcoded.
        assert!(inline_version_gate(&plain, &inline, &new).is_ok());
        // A node of an older build: refused, on the stream's transcode section, naming it.
        let problems = inline_version_gate(&plain, &inline, &mixed).unwrap_err();
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].path, "streams[1].transcode");
        assert!(
            problems[0].message.contains("c (cluster protocol 1.0)"),
            "{}",
            problems[0].message
        );
        // A change that leaves the inline stream as it is passes, so an old node that joins
        // later does not block other changes; switching transcoding off passes too.
        assert!(inline_version_gate(&inline, &config(true, "b"), &mixed).is_ok());
        assert!(inline_version_gate(&inline, &plain, &mixed).is_ok());
    }

    fn parse(json: &str) -> Config {
        gammity_config::parse_str(json).unwrap()
    }

    #[test]
    fn a_node_whose_protocol_is_not_known_counts_as_old() {
        let plain = config(false, "a");
        let inline = config(true, "a");
        // No status yet, or down: the node may run any build.
        let unknown = [
            ("b".to_owned(), Some("1.1".to_owned())),
            ("c".to_owned(), None),
        ];
        let problems = inline_version_gate(&plain, &inline, &unknown).unwrap_err();
        assert_eq!(problems[0].path, "streams[1].transcode");
        assert!(
            problems[0]
                .message
                .contains("c (cluster protocol not known")
        );
    }

    fn policy(json: &str) -> Config {
        gammity_config::parse_str(&format!(
            r#"{{ "version": 1, "cluster": {{ "id": "a",
                "secret": "test-cluster-secret-0123456789abcdef", "allow_plaintext": true,
                "sync": {{ "share": ["streams"] {json} }},
                "nodes": [ {{ "id": "a", "url": "http://127.0.0.1:1", "roles": ["controller"] }} ] }},
              "nodes": [ {{ "id": "b", "relation": "neighbor", "url": "http://127.0.0.1:2" }} ] }}"#
        ))
        .unwrap()
    }

    #[test]
    fn a_node_policy_waits_until_every_node_speaks_1_2() {
        let plain = policy("");
        let mut narrowed = plain.clone();
        narrowed.nodes[0] = serde_json::from_value(serde_json::json!({
            "id": "b", "relation": "neighbor", "url": "http://127.0.0.1:2",
            "sync": { "streams": "none" } }))
        .unwrap();
        narrowed.resolve();
        let own = policy(r#", "own": ["inputs"]"#);
        let new = [("b".to_owned(), Some("1.2".to_owned()))];
        let old = [("b".to_owned(), Some("1.1".to_owned()))];
        let unknown = [("b".to_owned(), None)];
        assert!(node_policy_gate(&plain, &narrowed, &new).is_ok());
        assert!(node_policy_gate(&plain, &own, &new).is_ok());
        // A node on 1.1: refused with the message of the version gates, at the place the
        // policy is written.
        let p = node_policy_gate(&plain, &narrowed, &old).unwrap_err();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].path, "nodes[0].sync");
        assert!(
            p[0].message
                .starts_with("not every node of the cluster can run")
                && p[0].message.contains("b (cluster protocol 1.1)")
                && p[0].message.contains("update every node first"),
            "{}",
            p[0].message
        );
        let p = node_policy_gate(&plain, &own, &unknown).unwrap_err();
        assert_eq!(p[0].path, "cluster.sync.own");
        assert!(p[0].message.contains("not known"));
        // Unchanged policies pass, and so does removing one.
        assert!(node_policy_gate(&narrowed, &narrowed, &old).is_ok());
        assert!(node_policy_gate(&narrowed, &plain, &old).is_ok());
        assert!(node_policy_gate(&own, &plain, &old).is_ok());
    }

    /// A 0.8.0 member reads the manifest of the shared state with `ClusterSync` and
    /// `ClusterGroup` that refuse unknown fields (its schema is the fixture of the pairing
    /// tests): a manifest that carries `own` does not parse there, so the whole shared state
    /// is refused. The gate must therefore stop `own` while any member may be older.
    #[test]
    fn own_in_a_manifest_does_not_parse_on_0_8_0_so_it_is_gated() {
        let schema: serde_json::Value = serde_json::from_str(include_str!(
            "../../../gammity/tests/fixtures/cluster-0.8.0.schema.json"
        ))
        .unwrap();
        let sync = &schema["$defs"]["ClusterSync"];
        assert_eq!(sync["additionalProperties"], false);
        assert!(sync["properties"].get("own").is_none());
        assert!(sync["properties"].get("share").is_some());
        // The manifest of a cluster with `own` writes the field into `sync`.
        let with_own = policy(r#", "own": ["inputs"]"#);
        let manifest = gammity_config::shared::Manifest::of(with_own.cluster.as_ref().unwrap());
        let json = serde_json::to_value(&manifest).unwrap();
        assert_eq!(json["sync"]["own"][0], "inputs");
        // Every release before 1.2 refuses it: changing or setting `own` is refused, for the
        // cluster and for a group, for an old and for an unknown member.
        let plain = policy("");
        let old = [("b".to_owned(), Some("1.1".to_owned()))];
        let unknown = [("b".to_owned(), None)];
        for peers in [&old[..], &unknown[..]] {
            let p = node_policy_gate(&plain, &with_own, peers).unwrap_err();
            assert_eq!(p[0].path, "cluster.sync.own");
            assert!(
                p[0].message
                    .starts_with("not every node of the cluster can run")
            );
            // Changing the list is a change as well.
            let other = policy(r#", "own": ["outputs"]"#);
            assert!(node_policy_gate(&with_own, &other, peers).is_err());
        }
        let group_own = |own: &str| {
            let mut c = policy("");
            c.cluster.as_mut().unwrap().groups = serde_json::from_value(serde_json::json!([
                { "id": "g", "nodes": ["b"], "sync": { "share": ["users"], "own": [own] } }
            ]))
            .unwrap();
            c
        };
        let p = node_policy_gate(&plain, &group_own("inputs"), &old).unwrap_err();
        assert_eq!(p[0].path, "cluster.groups[0].sync.own");
        // A newer cluster passes, and so does leaving it as it is.
        let new = [("b".to_owned(), Some("1.2".to_owned()))];
        assert!(node_policy_gate(&plain, &with_own, &new).is_ok());
        assert!(node_policy_gate(&with_own, &with_own, &old).is_ok());
    }

    #[test]
    fn a_dvr_policy_of_a_node_waits_until_every_node_speaks_1_2() {
        let plain = policy("");
        let mut recording = plain.clone();
        recording.nodes[0] = serde_json::from_value(serde_json::json!({
            "id": "b", "relation": "neighbor", "url": "http://127.0.0.1:2",
            "dvr": { "record": { "tags": ["important"] }, "retention_h": 120,
                     "storage_sync": false, "fallback": "redirect" } }))
        .unwrap();
        recording.resolve();
        let new = [("b".to_owned(), Some("1.2".to_owned()))];
        let old = [("b".to_owned(), Some("1.1".to_owned()))];
        assert!(node_policy_gate(&plain, &recording, &new).is_ok());
        let p = node_policy_gate(&plain, &recording, &old).unwrap_err();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].path, "nodes[0].dvr");
        assert!(
            p[0].message.contains("b (cluster protocol 1.1)"),
            "{}",
            p[0].message
        );
        // A changed policy is gated too; an unchanged or removed one passes.
        let mut changed = recording.clone();
        changed.nodes[0] = serde_json::from_value(serde_json::json!({
            "id": "b", "relation": "neighbor", "url": "http://127.0.0.1:2",
            "dvr": { "record": "none" } }))
        .unwrap();
        changed.resolve();
        assert!(node_policy_gate(&recording, &changed, &old).is_err());
        assert!(node_policy_gate(&recording, &recording, &old).is_ok());
        assert!(node_policy_gate(&recording, &plain, &old).is_ok());
    }

    #[test]
    fn a_transcoding_policy_of_a_node_waits_until_every_node_speaks_1_2() {
        let plain = policy("");
        let mut lighter = plain.clone();
        lighter.nodes[0] = serde_json::from_value(serde_json::json!({
            "id": "b", "relation": "neighbor", "url": "http://127.0.0.1:2",
            "transcoding": { "profiles": [ { "id": "hd", "hw": "none",
                "rendition_overrides": [ { "id": "1080p", "video": { "bitrate_kbps": 3000 } } ] } ] } }))
        .unwrap();
        lighter.resolve();
        let new = [("b".to_owned(), Some("1.2".to_owned()))];
        let old = [("b".to_owned(), Some("1.1".to_owned()))];
        assert!(node_policy_gate(&plain, &lighter, &new).is_ok());
        let p = node_policy_gate(&plain, &lighter, &old).unwrap_err();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].path, "nodes[0].transcoding");
        assert!(
            p[0].message.contains("b (cluster protocol 1.1)"),
            "{}",
            p[0].message
        );
        // A changed policy is gated too; an unchanged or removed one passes.
        let mut changed = lighter.clone();
        changed.nodes[0] = serde_json::from_value(serde_json::json!({
            "id": "b", "relation": "neighbor", "url": "http://127.0.0.1:2",
            "transcoding": { "profiles": [ { "id": "hd", "on_full": "cpu" } ] } }))
        .unwrap();
        changed.resolve();
        assert!(node_policy_gate(&lighter, &changed, &old).is_err());
        assert!(node_policy_gate(&lighter, &lighter, &old).is_ok());
        assert!(node_policy_gate(&lighter, &plain, &old).is_ok());
    }

    #[test]
    fn every_key_a_1_0_node_does_not_know_is_gated() {
        let old = [("c".to_owned(), Some("1.0".to_owned()))];
        let plain = config(false, "a");
        // A disabled transcode section (with its fallback setting) is a field a 1.0 parser
        // refuses as well.
        let disabled = parse(
            r#"{ "version": 1, "streams": [
                { "id": "tv", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
                  "transcode": { "enabled": false, "fallback": "off",
                    "renditions": [ { "id": "hd", "video": { "codec": "h264", "height": 720 } } ] } } ] }"#,
        );
        let p = inline_version_gate(&plain, &disabled, &old).unwrap_err();
        assert_eq!(p[0].path, "streams[0].transcode");
        // `outputs[].rendition` (validation refuses it without transcode, but the gate must not
        // depend on that).
        let bound = parse(
            r#"{ "version": 1, "streams": [
                { "id": "tv", "inputs": [ { "id": "i", "type": "udp", "address": "239.255.0.1" } ],
                  "outputs": [ { "type": "http_ts", "id": "p", "rendition": "source" } ] } ] }"#,
        );
        let p = inline_version_gate(&plain, &bound, &old).unwrap_err();
        assert_eq!(p[0].path, "streams[0].outputs[0].rendition");
        // `settings.transcoding.separate_streams`.
        let separate = parse(
            r#"{ "version": 1, "settings": { "transcoding": { "separate_streams": true } } }"#,
        );
        let p = inline_version_gate(&parse(r#"{ "version": 1 }"#), &separate, &old).unwrap_err();
        assert_eq!(p[0].path, "settings.transcoding.separate_streams");
        // Unchanged keys pass.
        assert!(inline_version_gate(&separate, &separate, &old).is_ok());
        assert!(inline_version_gate(&disabled, &disabled, &old).is_ok());
    }
}
