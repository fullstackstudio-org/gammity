//! [`SubscriberStore`]: every subscriber in memory, made durable by a snapshot plus an append
//! log (AD-30, see [`super::log`]).
//!
//! Reads take a short read lock on the in-memory maps (never across an await or file I/O).
//! Mutations go through one writer thread: it validates a batch against the current state,
//! appends it to the log and syncs, and only then changes the maps. A failed append fails
//! the mutation and leaves the state as it was. The writer compacts (new snapshot, empty
//! log) after [`StoreOptions::compact_lines`] lines or [`StoreOptions::compact_bytes`] bytes
//! and when the store closes.

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    fs::File,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, RwLock},
    time::{SystemTime, UNIX_EPOCH},
};

use gammity_config::Issue;
use tokio::sync::{broadcast, mpsc, oneshot};

use super::{
    log::{self, LogOp, OpenError, Records, SnapshotFile},
    model::{NewSubscriber, Subscriber, SubscriberPatch, SubscriberState},
};

/// Compact after this many log lines (AD-30).
pub const COMPACT_LINES: u64 = 5_000;
/// Compact after this many log bytes (AD-30).
pub const COMPACT_BYTES: u64 = 8 << 20;

/// Tunables of a store; the defaults are those of AD-30.
#[derive(Debug, Clone, Copy)]
pub struct StoreOptions {
    /// Compact after this many log lines.
    pub compact_lines: u64,
    /// Compact after this many log bytes.
    pub compact_bytes: u64,
    /// The clock for `created_at`/`updated_at` (Unix seconds).
    pub clock: fn() -> u64,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            compact_lines: COMPACT_LINES,
            compact_bytes: COMPACT_BYTES,
            clock: unix_now,
        }
    }
}

/// The current Unix time in seconds.
#[must_use]
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Why a mutation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// Field problems, with a path per problem.
    Invalid(Vec<Issue>),
    /// Another subscriber has this username.
    UsernameTaken(String),
    /// No subscriber with this id.
    NotFound(u64),
    /// Operation `index` of a bulk call failed; nothing of the batch was applied.
    Batch {
        /// Index of the failing operation.
        index: usize,
        /// Why it failed.
        error: Box<StoreError>,
    },
    /// Writing the log failed; nothing was applied.
    Io(String),
    /// A write failed and the log could not be cut back: the store refuses further changes
    /// until gammity restarts (the next load drops the damaged tail).
    Failed,
    /// The store is closed.
    Closed,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(issues) => {
                let text: Vec<String> = issues.iter().map(ToString::to_string).collect();
                write!(f, "invalid subscriber: {}", text.join("; "))
            }
            Self::UsernameTaken(name) => write!(f, "username {name:?} is already taken"),
            Self::NotFound(id) => write!(f, "subscriber {id} does not exist"),
            Self::Batch { index, error } => write!(f, "operation {index}: {error}"),
            Self::Io(e) => write!(f, "cannot write the subscriber log: {e}"),
            Self::Failed => f.write_str(
                "the subscriber store stopped accepting changes after a write error; restart gammity",
            ),
            Self::Closed => f.write_str("the subscriber store is closed"),
        }
    }
}

impl std::error::Error for StoreError {}

/// One operation of a mutation.
#[derive(Debug, Clone)]
pub enum Op {
    /// Create a subscriber.
    Create(NewSubscriber),
    /// Change fields of a subscriber.
    Update(u64, SubscriberPatch),
    /// Remove a subscriber.
    Delete(u64),
}

/// The sort order of [`ListQuery`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SortKey {
    /// By id (creation order).
    #[default]
    Id,
    /// By username.
    Username,
    /// By expiry; subscribers without one sort last.
    ExpiresAt,
    /// By creation time.
    CreatedAt,
}

/// A page of the subscriber list.
#[derive(Debug, Clone, Default)]
pub struct ListQuery {
    /// Case-insensitive substring of the username or the notes.
    pub search: Option<String>,
    /// Holds exactly this package name.
    pub package: Option<String>,
    /// In this state.
    pub state: Option<SubscriberState>,
    /// Sort order (ties by id).
    pub sort: SortKey,
    /// Reverse the order.
    pub descending: bool,
    /// Skip this many matches.
    pub offset: usize,
    /// At most this many items; 0 = all.
    pub limit: usize,
}

/// One page of matches.
#[derive(Debug, Clone, Default)]
pub struct ListPage {
    /// All matches, before paging.
    pub total: usize,
    /// The page.
    pub items: Vec<Arc<Subscriber>>,
}

/// Number of subscribers per state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StateCounts {
    /// Every subscriber.
    pub total: usize,
    /// [`SubscriberState::Active`].
    pub active: usize,
    /// [`SubscriberState::Expired`].
    pub expired: usize,
    /// [`SubscriberState::Disabled`].
    pub disabled: usize,
    /// [`SubscriberState::Trial`].
    pub trial: usize,
}

/// State shared by the handles and the writer.
#[derive(Debug)]
struct Shared {
    records: RwLock<Records>,
    last_seen: Mutex<HashMap<u64, u64>>,
    changes: broadcast::Sender<SubscriberChange>,
}

/// Capacity of the change channel ([`SubscriberStore::changes`]); a receiver that falls
/// further behind gets `Lagged` and must assume every subscriber changed.
pub const CHANGE_CAPACITY: usize = 1024;

/// One committed change of a subscriber, as [`SubscriberStore::changes`] reports it.
#[derive(Debug, Clone)]
pub struct SubscriberChange {
    /// The subscriber id.
    pub id: u64,
    /// The record before the change (`None` for a create).
    pub before: Option<Arc<Subscriber>>,
    /// The record after the change (`None` for a delete).
    pub after: Option<Arc<Subscriber>>,
}

impl Shared {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, Records> {
        self.records.read().unwrap_or_else(PoisonError::into_inner)
    }
}

type Reply<T> = oneshot::Sender<Result<T, StoreError>>;

enum Command {
    Mutate(Vec<Op>, Reply<Vec<Subscriber>>),
    Compact(Reply<()>),
    Close(Reply<()>),
}

/// The subscriber store. Cheap to clone; every clone talks to the same writer.
#[derive(Clone)]
pub struct SubscriberStore {
    shared: Arc<Shared>,
    tx: mpsc::Sender<Command>,
    dir: Arc<PathBuf>,
}

impl fmt::Debug for SubscriberStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubscriberStore")
            .field("dir", &self.dir)
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

impl SubscriberStore {
    /// Opens (or creates) the store in `dir` with the default options. Blocking: call it
    /// from a blocking context (`spawn_blocking`) inside a tokio runtime or outside one.
    pub fn open(dir: &Path) -> Result<Self, OpenError> {
        Self::open_with(dir, StoreOptions::default())
    }

    /// Like [`SubscriberStore::open`] with explicit options.
    pub fn open_with(dir: &Path, options: StoreOptions) -> Result<Self, OpenError> {
        log::create_dir(dir)?;
        let loaded = log::load(dir)?;
        if loaded.dropped > 0 {
            tracing::warn!(
                dir = %dir.display(),
                bytes = loaded.dropped,
                "dropped an incomplete tail of the subscriber log (an interrupted write)"
            );
        }
        let file = log::open_log(dir, loaded.log_len)?;
        let shared = Arc::new(Shared {
            records: RwLock::new(loaded.records),
            last_seen: Mutex::new(loaded.last_seen),
            changes: broadcast::channel(CHANGE_CAPACITY).0,
        });
        let (tx, rx) = mpsc::channel(64);
        let writer = Writer {
            dir: dir.to_path_buf(),
            shared: Arc::clone(&shared),
            file,
            log_len: loaded.log_len,
            log_lines: loaded.log_lines,
            seq: loaded.seq,
            next_id: loaded.next_id,
            failed: false,
            options,
        };
        std::thread::Builder::new()
            .name("gammity-subscribers".into())
            .spawn(move || writer.run(rx))?;
        tracing::info!(
            dir = %dir.display(),
            subscribers = shared.read().by_id.len(),
            "subscriber store opened"
        );
        Ok(Self {
            shared,
            tx,
            dir: Arc::new(dir.to_path_buf()),
        })
    }

    /// The directory of the store.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    async fn call<T>(&self, make: impl FnOnce(Reply<T>) -> Command) -> Result<T, StoreError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(make(reply))
            .await
            .map_err(|_| StoreError::Closed)?;
        rx.await.map_err(|_| StoreError::Closed)?
    }

    async fn one(&self, op: Op) -> Result<Subscriber, StoreError> {
        match self.call(|r| Command::Mutate(vec![op], r)).await {
            Ok(mut v) => v.pop().ok_or(StoreError::Closed),
            Err(StoreError::Batch { error, .. }) => Err(*error),
            Err(e) => Err(e),
        }
    }

    /// Creates a subscriber; returns it with its id.
    pub async fn create(&self, new: NewSubscriber) -> Result<Subscriber, StoreError> {
        self.one(Op::Create(new)).await
    }

    /// Changes fields of subscriber `id`; returns the new record.
    pub async fn update(&self, id: u64, patch: SubscriberPatch) -> Result<Subscriber, StoreError> {
        self.one(Op::Update(id, patch)).await
    }

    /// Removes subscriber `id`; returns the removed record.
    pub async fn delete(&self, id: u64) -> Result<Subscriber, StoreError> {
        self.one(Op::Delete(id)).await
    }

    /// Applies `ops` as one batch (one log write, one sync): all of them or none. Returns
    /// one record per operation (the removed one for a delete).
    pub async fn bulk(&self, ops: Vec<Op>) -> Result<Vec<Subscriber>, StoreError> {
        if ops.is_empty() {
            return Ok(Vec::new());
        }
        self.call(|r| Command::Mutate(ops, r)).await
    }

    /// Writes a snapshot and empties the log now.
    pub async fn compact(&self) -> Result<(), StoreError> {
        self.call(Command::Compact).await
    }

    /// Compacts and stops the writer; later mutations fail with [`StoreError::Closed`].
    /// Reads keep working on the last state.
    pub async fn close(&self) -> Result<(), StoreError> {
        self.call(Command::Close).await
    }

    /// Every committed change from now on, in commit order (one per operation of a batch).
    #[must_use]
    pub fn changes(&self) -> broadcast::Receiver<SubscriberChange> {
        self.shared.changes.subscribe()
    }

    /// The subscriber with `id`.
    #[must_use]
    pub fn get(&self, id: u64) -> Option<Arc<Subscriber>> {
        self.shared.read().by_id.get(&id).cloned()
    }

    /// The subscriber with `username` (exact match).
    #[must_use]
    pub fn by_username(&self, username: &str) -> Option<Arc<Subscriber>> {
        let records = self.shared.read();
        records
            .by_username
            .get(username)
            .and_then(|id| records.by_id.get(id))
            .cloned()
    }

    /// Number of subscribers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.shared.read().by_id.len()
    }

    /// Whether there are no subscribers.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Subscribers matching `query` at Unix second `now`, sorted and paged.
    #[must_use]
    pub fn list(&self, query: &ListQuery, now: u64) -> ListPage {
        let search = query.search.as_deref().map(str::to_lowercase);
        let mut items: Vec<Arc<Subscriber>> = {
            let records = self.shared.read();
            records
                .by_id
                .values()
                .filter(|s| query.state.is_none_or(|state| s.state(now) == state))
                .filter(|s| {
                    query
                        .package
                        .as_deref()
                        .is_none_or(|p| s.packages.iter().any(|have| have == p))
                })
                .filter(|s| {
                    search.as_deref().is_none_or(|needle| {
                        s.username.to_lowercase().contains(needle)
                            || s.notes.to_lowercase().contains(needle)
                    })
                })
                .cloned()
                .collect()
        };
        match query.sort {
            SortKey::Id => items.sort_unstable_by_key(|s| s.id),
            SortKey::Username => {
                items.sort_unstable_by(|a, b| a.username.cmp(&b.username).then(a.id.cmp(&b.id)));
            }
            SortKey::ExpiresAt => {
                items.sort_unstable_by_key(|s| (s.expires_at.is_none(), s.expires_at, s.id))
            }
            SortKey::CreatedAt => items.sort_unstable_by_key(|s| (s.created_at, s.id)),
        }
        if query.descending {
            items.reverse();
        }
        let total = items.len();
        let items = items
            .into_iter()
            .skip(query.offset)
            .take(if query.limit == 0 {
                usize::MAX
            } else {
                query.limit
            })
            .collect();
        ListPage { total, items }
    }

    /// Number of subscribers per state at Unix second `now`.
    #[must_use]
    pub fn counts(&self, now: u64) -> StateCounts {
        let records = self.shared.read();
        let mut counts = StateCounts {
            total: records.by_id.len(),
            ..StateCounts::default()
        };
        for s in records.by_id.values() {
            match s.state(now) {
                SubscriberState::Active => counts.active += 1,
                SubscriberState::Expired => counts.expired += 1,
                SubscriberState::Disabled => counts.disabled += 1,
                SubscriberState::Trial => counts.trial += 1,
            }
        }
        counts
    }

    /// How many subscribers hold each package name.
    #[must_use]
    pub fn package_counts(&self) -> BTreeMap<String, usize> {
        let records = self.shared.read();
        let mut counts = BTreeMap::new();
        for s in records.by_id.values() {
            for p in &s.packages {
                *counts.entry(p.clone()).or_insert(0) += 1;
            }
        }
        counts
    }

    /// Records that subscriber `id` was seen at Unix second `at`. Kept in memory and
    /// written with the next compaction only.
    pub fn touch(&self, id: u64, at: u64) {
        if self.shared.read().by_id.contains_key(&id) {
            let mut seen = self
                .shared
                .last_seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = seen.entry(id).or_insert(at);
            *entry = (*entry).max(at);
        }
    }

    /// When subscriber `id` was last seen (Unix seconds).
    #[must_use]
    pub fn last_seen(&self, id: u64) -> Option<u64> {
        self.shared
            .last_seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)
            .copied()
    }
}

/// The writer thread: owns the log file.
struct Writer {
    dir: PathBuf,
    shared: Arc<Shared>,
    file: File,
    log_len: u64,
    log_lines: u64,
    seq: u64,
    next_id: u64,
    failed: bool,
    options: StoreOptions,
}

/// Changes staged by a batch before it is committed.
#[derive(Default)]
struct Staged {
    records: HashMap<u64, Option<Subscriber>>,
    usernames: HashMap<String, Option<u64>>,
}

impl Writer {
    fn run(mut self, mut rx: mpsc::Receiver<Command>) {
        while let Some(command) = rx.blocking_recv() {
            match command {
                Command::Mutate(ops, reply) => {
                    let result = self.mutate(ops);
                    let _ = reply.send(result);
                    if (self.log_lines >= self.options.compact_lines
                        || self.log_len >= self.options.compact_bytes)
                        && let Err(e) = self.compact()
                    {
                        tracing::warn!(error = %e, "subscriber store compaction failed");
                    }
                }
                Command::Compact(reply) => {
                    let _ = reply.send(self.compact());
                }
                Command::Close(reply) => {
                    let result = self.compact();
                    rx.close();
                    let _ = reply.send(result);
                    tracing::info!(dir = %self.dir.display(), "subscriber store closed");
                    return;
                }
            }
        }
        // Every handle is gone.
        if let Err(e) = self.compact() {
            tracing::warn!(error = %e, "subscriber store compaction at close failed");
        }
    }

    fn mutate(&mut self, ops: Vec<Op>) -> Result<Vec<Subscriber>, StoreError> {
        if self.failed {
            return Err(StoreError::Failed);
        }
        let now = (self.options.clock)();
        let mut staged = Staged::default();
        let mut log_ops = Vec::with_capacity(ops.len());
        let mut results = Vec::with_capacity(ops.len());
        let mut next_id = self.next_id;
        for (index, op) in ops.into_iter().enumerate() {
            let outcome = self.stage(op, now, &mut next_id, &mut staged);
            match outcome {
                Ok((log_op, record)) => {
                    log_ops.push(log_op);
                    results.push(record);
                }
                Err(error) => {
                    return Err(StoreError::Batch {
                        index,
                        error: Box::new(error),
                    });
                }
            }
        }
        let bytes = log::encode_batch(&log_ops, self.seq + 1);
        if let Err((e, restored)) = log::append(&mut self.file, &bytes, self.log_len) {
            if !restored {
                self.failed = true;
            }
            tracing::error!(error = %e, "cannot write the subscriber log; the change is refused");
            return Err(StoreError::Io(e.to_string()));
        }
        self.log_len += bytes.len() as u64;
        self.log_lines += log_ops.len() as u64;
        self.seq += log_ops.len() as u64;
        self.next_id = next_id;
        let deleted: Vec<u64> = log_ops
            .iter()
            .filter_map(|op| match op {
                LogOp::Delete(id) => Some(*id),
                LogOp::Put(_) => None,
            })
            .collect();
        {
            let mut records = self
                .shared
                .records
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let listening = self.shared.changes.receiver_count() > 0;
            for op in log_ops {
                if !listening {
                    records.apply(op);
                    continue;
                }
                let id = match &op {
                    LogOp::Put(s) => s.id,
                    LogOp::Delete(id) => *id,
                };
                let before = records.by_id.get(&id).cloned();
                records.apply(op);
                let after = records.by_id.get(&id).cloned();
                // Nobody listening is not an error.
                let _ = self
                    .shared
                    .changes
                    .send(SubscriberChange { id, before, after });
            }
        }
        if !deleted.is_empty() {
            let mut seen = self
                .shared
                .last_seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for id in deleted {
                seen.remove(&id);
            }
        }
        Ok(results)
    }

    /// The current record `id`, staged changes first.
    fn current(&self, id: u64, staged: &Staged) -> Option<Subscriber> {
        match staged.records.get(&id) {
            Some(record) => record.clone(),
            None => self.shared.read().by_id.get(&id).map(|s| (**s).clone()),
        }
    }

    /// Whether `username` belongs to someone other than `id`, staged changes first.
    fn taken(&self, username: &str, id: u64, staged: &Staged) -> bool {
        let owner = match staged.usernames.get(username) {
            Some(owner) => *owner,
            None => self.shared.read().by_username.get(username).copied(),
        };
        owner.is_some_and(|owner| owner != id)
    }

    fn check(&self, s: &Subscriber, staged: &Staged) -> Result<(), StoreError> {
        let issues = s.issues();
        if !issues.is_empty() {
            return Err(StoreError::Invalid(issues));
        }
        if self.taken(&s.username, s.id, staged) {
            return Err(StoreError::UsernameTaken(s.username.clone()));
        }
        Ok(())
    }

    fn stage(
        &self,
        op: Op,
        now: u64,
        next_id: &mut u64,
        staged: &mut Staged,
    ) -> Result<(LogOp, Subscriber), StoreError> {
        match op {
            Op::Create(new) => {
                let s = new.into_subscriber(*next_id, now);
                self.check(&s, staged)?;
                *next_id += 1;
                staged.usernames.insert(s.username.clone(), Some(s.id));
                staged.records.insert(s.id, Some(s.clone()));
                Ok((LogOp::Put(s.clone()), s))
            }
            Op::Update(id, patch) => {
                let old = self.current(id, staged).ok_or(StoreError::NotFound(id))?;
                let mut s = old.clone();
                patch.apply(&mut s);
                s.updated_at = now.max(old.created_at);
                self.check(&s, staged)?;
                if old.username != s.username {
                    staged.usernames.insert(old.username, None);
                    staged.usernames.insert(s.username.clone(), Some(id));
                }
                staged.records.insert(id, Some(s.clone()));
                Ok((LogOp::Put(s.clone()), s))
            }
            Op::Delete(id) => {
                let old = self.current(id, staged).ok_or(StoreError::NotFound(id))?;
                staged.usernames.insert(old.username.clone(), None);
                staged.records.insert(id, None);
                Ok((LogOp::Delete(id), old))
            }
        }
    }

    fn compact(&mut self) -> Result<(), StoreError> {
        if self.failed {
            return Err(StoreError::Failed);
        }
        let snapshot = {
            let records = self.shared.read();
            let mut subscribers: Vec<Subscriber> =
                records.by_id.values().map(|s| (**s).clone()).collect();
            subscribers.sort_unstable_by_key(|s| s.id);
            SnapshotFile {
                version: log::FORMAT_VERSION,
                seq: self.seq,
                next_id: self.next_id,
                subscribers,
                last_seen: self
                    .shared
                    .last_seen
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                    .map(|(k, v)| (*k, *v))
                    .collect(),
            }
        };
        log::write_snapshot(&self.dir, &snapshot).map_err(|e| StoreError::Io(e.to_string()))?;
        // From here the snapshot holds everything; a failed truncate only leaves lines the
        // next load skips (their sequence numbers are not above the snapshot's).
        match log::truncate_log(&self.file) {
            Ok(()) => {
                self.log_len = 0;
                self.log_lines = 0;
                Ok(())
            }
            Err(e) => {
                self.failed = true;
                Err(StoreError::Io(e.to_string()))
            }
        }
    }
}
