//! The audit log: who changed what in gammity, when and from where (AD-41).
//!
//! An append-only JSON Lines file per month, `<data_dir>/audit/YYYY-MM.jsonl` ([`store`]),
//! written by one writer task that is fed through a bounded queue. Writing the log never
//! fails or delays the action it records: a full queue drops the record (counted, logged), a
//! failing write is an error log line and `status.writable: false` in `GET /audit`.
//!
//! What is recorded:
//!
//! - every change of the config made through the API, with the diff of the redacted config
//!   ([`diff`]; secrets never enter the log, a changed secret is marked `changed: true`),
//!   from the one function all config mutations pass ([`AuditLog::config_change`]),
//! - every other mutating request (restart, close a session, ...), recorded by the access
//!   guard when the request did not record itself ([`context`]),
//! - logins, failed logins (the attempted name, never the password; one record per address
//!   per minute) and logouts,
//! - edits of the config file itself, noticed through the store's change events, with actor
//!   `file` (`config.reload`).
//!
//! `settings.audit` (read live) switches it off and sets the retention. Reading is for
//! administrators only (`GET /audit`, see [`crate::routes::audit`]).

pub mod context;
pub mod diff;
pub mod record;
pub mod store;

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use gammity_config::model::Config;
use gammity_config::{ChangeSource, ConfigEvent, ConfigStore};
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::session_stats::record::{day_of, unix_ms};
pub use context::{Hint, RequestAudit};
pub use record::{AuditActor, AuditChange, AuditRecord, AuditRecords, AuditStatus, Who, month_of};

/// Records the writer queue holds; more are dropped (and counted) until it catches up.
const QUEUE: usize = 4096;
/// Most lines written in one go.
const BATCH: usize = 256;
/// How often the open file is synced and the day change is looked for.
const TICK: Duration = Duration::from_secs(5);
/// How long a failing write or a full queue stays quiet in the log.
const LOG_EVERY: Duration = Duration::from_secs(60);
/// One failed-login record per address per this long.
const FAILED_LOGIN_EVERY: Duration = Duration::from_secs(60);
/// Longest attempted user name kept in a failed-login record.
const MAX_NAME: usize = 64;

enum Msg {
    Line {
        month: i64,
        line: String,
    },
    /// Write what is queued, sync, and answer.
    Flush(oneshot::Sender<()>),
    /// Like `Flush`, then stop.
    Stop(oneshot::Sender<()>),
}

struct Inner {
    config: ConfigStore,
    tx: mpsc::Sender<Msg>,
    rx: Mutex<Option<mpsc::Receiver<Msg>>>,
    events: Mutex<Option<broadcast::Receiver<ConfigEvent>>>,
    /// The config the file-edit watcher compares the next file change with.
    last: Mutex<Arc<Config>>,
    /// Who triggered the next file reload (`POST /config/reload`).
    pending_reload: Mutex<Option<Who>>,
    failed_logins: Mutex<HashMap<Option<IpAddr>, Instant>>,
    dropped: AtomicU64,
    written: AtomicU64,
    writable: AtomicBool,
    /// Config changes whose diff is still being made.
    pending_diffs: AtomicU64,
    last_queue_log: Mutex<Option<Instant>>,
}

/// The audit log: the writer of the files and the entry point of everything that is
/// recorded. Cheap to clone; clones share state.
#[derive(Clone)]
pub struct AuditLog {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for AuditLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuditLog")
            .field("written", &self.inner.written.load(Ordering::Relaxed))
            .field("dropped", &self.inner.dropped.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl AuditLog {
    /// The audit log of a server with this config. Records only start to be written once
    /// [`AuditLog::start`] ran inside a tokio runtime.
    #[must_use]
    pub fn new(config: ConfigStore) -> Self {
        Self::with_queue(config, QUEUE)
    }

    /// [`AuditLog::new`] with a writer queue of `queue` records.
    #[must_use]
    pub(crate) fn with_queue(config: ConfigStore, queue: usize) -> Self {
        let (tx, rx) = mpsc::channel(queue);
        // Subscribed now, so no edit of the file between here and `start` is missed.
        let events = config.subscribe();
        let last = config.config();
        Self {
            inner: Arc::new(Inner {
                config,
                tx,
                rx: Mutex::new(Some(rx)),
                events: Mutex::new(Some(events)),
                last: Mutex::new(last),
                pending_reload: Mutex::new(None),
                failed_logins: Mutex::new(HashMap::new()),
                dropped: AtomicU64::new(0),
                written: AtomicU64::new(0),
                writable: AtomicBool::new(true),
                pending_diffs: AtomicU64::new(0),
                last_queue_log: Mutex::new(None),
            }),
        }
    }

    /// Starts the writer task and the watcher of the config file. Does nothing the second
    /// time. The watcher ends with `cancel`; the writer ends with [`AuditLog::shutdown`].
    pub fn start(&self, cancel: &CancellationToken) {
        let rx = self
            .inner
            .rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(rx) = rx else { return };
        tokio::spawn(run_writer(Arc::clone(&self.inner), rx));
        let events = self
            .inner
            .events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(events) = events {
            tokio::spawn(watch_file(self.clone(), events, cancel.clone()));
        }
    }

    /// The directory of the files.
    #[must_use]
    pub fn dir(&self) -> PathBuf {
        self.inner.dir()
    }

    /// How the log is doing.
    #[must_use]
    pub fn status(&self) -> AuditStatus {
        AuditStatus {
            enabled: self.inner.config.config().settings.audit.enabled,
            writable: self.inner.writable.load(Ordering::Relaxed),
            written: self.inner.written.load(Ordering::Relaxed),
            dropped: self.inner.dropped.load(Ordering::Relaxed),
        }
    }

    /// Records written to the files since the start.
    #[must_use]
    pub fn written(&self) -> u64 {
        self.inner.written.load(Ordering::Relaxed)
    }

    /// Records lost since the start (full queue, failed write).
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.inner.dropped.load(Ordering::Relaxed)
    }

    /// Waits until everything queued so far is written and synced.
    pub async fn flush(&self) {
        self.wait_for_diffs().await;
        let (tx, rx) = oneshot::channel();
        if self.inner.tx.send(Msg::Flush(tx)).await.is_ok() {
            let _ = rx.await;
        }
    }

    /// Writes everything that is queued, syncs and closes the file, and stops the writer.
    /// Waits for it at most a few seconds.
    pub async fn shutdown(&self) {
        self.wait_for_diffs().await;
        let (tx, rx) = oneshot::channel();
        if self.inner.tx.send(Msg::Stop(tx)).await.is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(5), rx).await;
        }
    }

    /// Waits (briefly) for the diffs of config changes that are still being made.
    async fn wait_for_diffs(&self) {
        for _ in 0..2000 {
            if self.inner.pending_diffs.load(Ordering::Acquire) == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// Adds `record` to the log. Never blocks and never fails: a full queue drops it.
    pub fn record(&self, record: &AuditRecord) {
        if !self.inner.config.config().settings.audit.enabled {
            return;
        }
        let Ok(line) = serde_json::to_string(record) else {
            return;
        };
        let month = crate::session_stats::record::parse_rfc3339(&record.time)
            .map_or_else(|| month_of(unix_ms(SystemTime::now())), month_of);
        let sent = self.inner.tx.try_send(Msg::Line { month, line });
        if sent.is_err() {
            self.inner.dropped.fetch_add(1, Ordering::Relaxed);
            let mut last = self
                .inner
                .last_queue_log
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if last.is_none_or(|t| t.elapsed() >= LOG_EVERY) {
                tracing::error!(
                    action = %record.action,
                    "the audit log queue is full: audit records are being lost"
                );
                *last = Some(Instant::now());
            }
        }
    }

    /// Records a change of the config made by the current request (or by the system when
    /// there is none): the diff of the redacted configs, with the action and the target of
    /// the route. Called from the one place every config mutation passes. The request is
    /// marked as recorded at once; the diff is made on the blocking pool, so the answer to the
    /// client does not wait for it. Needs a tokio runtime.
    pub fn config_change(
        &self,
        request: Option<&RequestAudit>,
        before: Arc<Config>,
        after: Arc<Config>,
        revision_before: &str,
        revision_after: &str,
    ) {
        if let Some(r) = request {
            r.mark_handled();
        }
        if !self.inner.config.config().settings.audit.enabled {
            return;
        }
        let (who, action, hint, params) = describe(request, "config.update");
        let log = self.clone();
        let revisions = (revision_before.to_owned(), revision_after.to_owned());
        let time = unix_ms(SystemTime::now());
        self.inner.pending_diffs.fetch_add(1, Ordering::AcqRel);
        // Fire and forget: a panic or a shutdown in between loses one record, never the action.
        drop(tokio::task::spawn_blocking(move || {
            let diff = diff::diff(&to_json(&before), &to_json(&after));
            let mut record = AuditRecord::new(&who, &action, time);
            record.target = hint
                .target
                .or_else(|| params.first().map(|(_, v)| v.clone()))
                .or_else(|| target_of(&diff.changes));
            record.detail = hint.detail;
            record.revision_before = Some(revisions.0);
            record.revision_after = Some(revisions.1);
            record.changes = diff.changes;
            record.changes_truncated = diff.truncated;
            log.record(&record);
            log.inner.pending_diffs.fetch_sub(1, Ordering::AcqRel);
        }));
    }

    /// Records the shared config of the cluster applied on this node (AD-55, task 15.3): actor
    /// `cluster`, name `cluster:<controller>`, and in `detail` the original actor on the
    /// controller and the shared revision. The controller's own record of the change (with
    /// the real actor) is the authoritative one.
    #[allow(clippy::too_many_arguments)]
    pub fn cluster_change(
        &self,
        controller: &str,
        original_actor: Option<&str>,
        shared_revision: &str,
        before: Arc<Config>,
        after: Arc<Config>,
        revision_before: &str,
        revision_after: &str,
    ) {
        if !self.inner.config.config().settings.audit.enabled {
            return;
        }
        let who = Who {
            actor: AuditActor::Cluster,
            name: Some(format!("cluster:{controller}")),
            role: None,
            ip: None,
        };
        let detail = serde_json::json!({
            "controller": controller,
            "original_actor": original_actor,
            "shared_revision": shared_revision,
        });
        let log = self.clone();
        let revisions = (revision_before.to_owned(), revision_after.to_owned());
        let time = unix_ms(SystemTime::now());
        self.inner.pending_diffs.fetch_add(1, Ordering::AcqRel);
        drop(tokio::task::spawn_blocking(move || {
            let diff = diff::diff(&to_json(&before), &to_json(&after));
            let mut record = AuditRecord::new(&who, "config.cluster", time);
            record.target = target_of(&diff.changes);
            record.detail = Some(detail);
            record.revision_before = Some(revisions.0);
            record.revision_after = Some(revisions.1);
            record.changes = diff.changes;
            record.changes_truncated = diff.truncated;
            log.record(&record);
            log.inner.pending_diffs.fetch_sub(1, Ordering::AcqRel);
        }));
    }

    /// Records a change of the config that gammity made itself on behalf of another node or
    /// a running procedure (a node that joined through a join code, a step of a secret
    /// rotation; task 18.6): actor `system` with `name`, the action, and the diff of the
    /// redacted configs.
    #[allow(clippy::too_many_arguments)]
    pub fn system_change(
        &self,
        name: &str,
        action: &str,
        detail: serde_json::Value,
        before: Arc<Config>,
        after: Arc<Config>,
        revision_before: &str,
        revision_after: &str,
    ) {
        if !self.inner.config.config().settings.audit.enabled {
            return;
        }
        let who = Who {
            actor: AuditActor::System,
            name: Some(name.to_owned()),
            role: None,
            ip: None,
        };
        let log = self.clone();
        let action = action.to_owned();
        let revisions = (revision_before.to_owned(), revision_after.to_owned());
        let time = unix_ms(SystemTime::now());
        self.inner.pending_diffs.fetch_add(1, Ordering::AcqRel);
        drop(tokio::task::spawn_blocking(move || {
            let diff = diff::diff(&to_json(&before), &to_json(&after));
            let mut record = AuditRecord::new(&who, &action, time);
            record.target = target_of(&diff.changes);
            record.detail = Some(detail);
            record.revision_before = Some(revisions.0);
            record.revision_after = Some(revisions.1);
            record.changes = diff.changes;
            record.changes_truncated = diff.truncated;
            log.record(&record);
            log.inner.pending_diffs.fetch_sub(1, Ordering::AcqRel);
        }));
    }

    /// Records something without a config change (a join code redeemed or refused, a step of
    /// a rotation): by the current request's caller when there is one, else by `system`.
    /// `detail` must never hold a secret or a code.
    pub fn event(
        &self,
        action: &str,
        target: Option<&str>,
        detail: serde_json::Value,
        failed: bool,
        ip: Option<IpAddr>,
    ) {
        if !self.inner.config.config().settings.audit.enabled {
            return;
        }
        let who = context::current().map_or_else(
            || Who {
                actor: AuditActor::System,
                name: None,
                role: None,
                ip,
            },
            |r| r.who.clone(),
        );
        let mut record = AuditRecord::new(&who, action, unix_ms(SystemTime::now()));
        record.target = target.map(str::to_owned);
        record.detail = Some(detail);
        if failed {
            "failed".clone_into(&mut record.result);
        }
        self.record(&record);
    }

    /// Records a request that changed no config (a restart, a closed session), as far as the
    /// request is known. What the request did not record itself, the guard records with this.
    pub fn action(&self, request: &RequestAudit, default_target: Option<String>) {
        let (who, action, hint, params) = describe(Some(request), "unknown");
        let mut record = AuditRecord::new(&who, &action, unix_ms(SystemTime::now()));
        record.target = hint
            .target
            .or_else(|| params.first().map(|(_, v)| v.clone()))
            .or(default_target);
        record.detail = hint.detail;
        self.record(&record);
        request.mark_handled();
    }

    /// Records a login.
    pub fn login(&self, user: &str, role: &str, ip: Option<IpAddr>) {
        let who = Who {
            actor: AuditActor::User,
            name: Some(user.to_owned()),
            role: Some(role.to_owned()),
            ip,
        };
        let mut record = AuditRecord::new(&who, "auth.login", unix_ms(SystemTime::now()));
        record.target = Some(user.to_owned());
        self.record(&record);
    }

    /// Records something that happened to remembered logins ("Keep me signed in") of the user
    /// `target`: `auth.remember_created`, `auth.remember_used`, `auth.remember_revoked` or
    /// `auth.remember_reuse`. The token itself is never recorded; `detail` names the device.
    pub fn remember(&self, who: &Who, action: &str, target: &str, detail: serde_json::Value) {
        let mut record = AuditRecord::new(who, action, unix_ms(SystemTime::now()));
        record.target = Some(target.to_owned());
        record.detail = Some(detail);
        if action == "auth.remember_reuse" {
            record.result = "failed".to_owned();
        }
        self.record(&record);
    }

    /// Records that the second-factor codes of `user` are refused for a while after too many
    /// wrong ones (from any address; `ip` is the last one).
    pub fn two_factor_locked(&self, user: &str, ip: Option<IpAddr>) {
        let who = Who {
            actor: AuditActor::System,
            name: None,
            role: None,
            ip,
        };
        let mut record = AuditRecord::new(&who, "auth.2fa_locked", unix_ms(SystemTime::now()));
        record.target = Some(user.to_owned());
        self.record(&record);
    }

    /// Records a refused login with the name that was tried (never the password): at most
    /// one record per address per minute, so a password guesser cannot fill the log.
    pub fn login_failed(&self, attempted: &str, ip: Option<IpAddr>) {
        {
            let mut seen = self
                .inner
                .failed_logins
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            if seen
                .get(&ip)
                .is_some_and(|t| now.duration_since(*t) < FAILED_LOGIN_EVERY)
            {
                return;
            }
            if seen.len() >= 1024 {
                seen.retain(|_, t| now.duration_since(*t) < FAILED_LOGIN_EVERY);
            }
            if seen.len() >= 1024 {
                // An address flood: the oldest are as good as gone.
                seen.clear();
            }
            seen.insert(ip, now);
        }
        let name: String = attempted
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_NAME)
            .collect();
        let who = Who {
            actor: AuditActor::User,
            name: Some(name.clone()),
            role: None,
            ip,
        };
        let mut record = AuditRecord::new(&who, "auth.login_failed", unix_ms(SystemTime::now()));
        record.target = Some(name);
        "failed".clone_into(&mut record.result);
        self.record(&record);
    }

    /// Says that the next reload of the config file is the doing of `who`
    /// (`POST /config/reload`), so the edit is not attributed to `file`.
    pub fn expect_reload(&self, who: Who) {
        *self
            .inner
            .pending_reload
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(who);
    }

    /// Forgets [`AuditLog::expect_reload`] (the reload changed nothing).
    pub fn cancel_reload(&self) {
        *self
            .inner
            .pending_reload
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The records that pass `filter`, newest first, after `after`: at most `limit` and the
    /// cursor of the next page when there are more.
    pub async fn read(
        &self,
        filter: store::Filter,
        after: Option<store::Cursor>,
        limit: usize,
    ) -> std::io::Result<(Vec<AuditRecord>, Option<store::Cursor>)> {
        let dir = self.dir();
        let page = tokio::task::spawn_blocking(move || {
            let mut records = Vec::new();
            let mut last = None;
            let mut more = false;
            let report = store::scan(&dir, &filter, after, &mut |l| {
                if records.len() == limit {
                    more = true;
                    return std::ops::ControlFlow::Break(());
                }
                last = Some(l.cursor);
                records.push(l.record);
                std::ops::ControlFlow::Continue(())
            })?;
            if report.corrupt_lines > 0 {
                tracing::debug!(
                    corrupt = report.corrupt_lines,
                    "skipped damaged lines in the audit log"
                );
            }
            Ok::<_, std::io::Error>((records, if more { last } else { None }))
        })
        .await;
        page.unwrap_or_else(|_| Err(std::io::Error::other("the reader stopped")))
    }
}

impl Inner {
    fn dir(&self) -> PathBuf {
        let cfg = self.config.config();
        crate::routes::image::data_dir(&cfg, self.config.path()).join(store::SUBDIR)
    }
}

/// The canonical JSON of a config.
fn to_json(config: &Config) -> Value {
    serde_json::to_value(config).unwrap_or(Value::Null)
}

/// Who, what, the hint of the handler and the route parameters of a request.
fn describe(
    request: Option<&RequestAudit>,
    fallback: &str,
) -> (Who, String, Hint, Vec<(String, String)>) {
    match request {
        Some(r) => {
            let hint = r.hint();
            let action = hint
                .action
                .clone()
                .unwrap_or_else(|| context::action_of(&r.method, &r.template));
            (r.who.clone(), action, hint, r.params.clone())
        }
        None => (
            Who {
                actor: AuditActor::System,
                name: None,
                role: None,
                ip: None,
            },
            fallback.to_owned(),
            Hint::default(),
            Vec::new(),
        ),
    }
}

/// The entry a set of changes is about: `streams[main]` of `streams[main].enabled`, when
/// every change is about the same one.
fn target_of(changes: &[AuditChange]) -> Option<String> {
    let mut found: Option<&str> = None;
    for c in changes {
        let rest = c.path.split_once('[')?.1;
        let key = rest.split_once(']')?.0;
        match found {
            None => found = Some(key),
            Some(k) if k == key => {}
            Some(_) => return None,
        }
    }
    found.map(str::to_owned)
}

/// Notices edits of the config file: records the diff with actor `file` (or the user who
/// asked for the reload).
async fn watch_file(
    log: AuditLog,
    mut events: broadcast::Receiver<ConfigEvent>,
    cancel: CancellationToken,
) {
    loop {
        let event = tokio::select! {
            () = cancel.cancelled() => return,
            e = events.recv() => e,
        };
        let source = match event {
            Ok(ConfigEvent::Changed { source, .. }) => Some(source),
            Ok(ConfigEvent::Invalid { .. }) => continue,
            // Missed some: the next comparison covers them (as an edit of the file).
            Err(broadcast::error::RecvError::Lagged(_)) => Some(ChangeSource::File),
            Err(broadcast::error::RecvError::Closed) => return,
        };
        let snapshot = log.inner.config.snapshot();
        let before = std::mem::replace(
            &mut *log
                .inner
                .last
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
            Arc::clone(&snapshot.config),
        );
        if source != Some(ChangeSource::File) || *before == *snapshot.config {
            continue;
        }
        let who = log
            .inner
            .pending_reload
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_else(Who::file);
        let diff = diff::diff(&to_json(&before), &to_json(&snapshot.config));
        let mut record = AuditRecord::new(&who, "config.reload", unix_ms(SystemTime::now()));
        record.revision_after = Some(snapshot.revision.short().to_owned());
        record.changes = diff.changes;
        record.changes_truncated = diff.truncated;
        log.record(&record);
    }
}

/// Logs a failing write now and then, not for every record.
#[derive(Debug, Default)]
struct WriteLog {
    last: Option<Instant>,
}

impl WriteLog {
    fn failed(&mut self, lost: usize, error: &std::io::Error) {
        if self.last.is_none_or(|t| t.elapsed() >= LOG_EVERY) {
            tracing::error!(lost, "cannot write the audit log: {error}");
            self.last = Some(Instant::now());
        }
    }
}

async fn run_writer(inner: Arc<Inner>, mut rx: mpsc::Receiver<Msg>) {
    let mut app = store::Appender::new();
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut maintained: Option<i64> = None;
    let mut log = WriteLog::default();
    housekeeping(&inner, &mut maintained).await;
    loop {
        tokio::select! {
            msg = rx.recv() => {
                let Some(first) = msg else { break };
                let mut batch: Vec<(i64, String)> = Vec::new();
                let mut waiting: Vec<oneshot::Sender<()>> = Vec::new();
                let mut stop = false;
                let mut next = Some(first);
                while let Some(m) = next.take() {
                    match m {
                        Msg::Line { month, line } => batch.push((month, line)),
                        Msg::Flush(tx) => waiting.push(tx),
                        Msg::Stop(tx) => {
                            waiting.push(tx);
                            stop = true;
                        }
                    }
                    if batch.len() < BATCH && !stop {
                        next = rx.try_recv().ok();
                    }
                }
                write(&inner, &mut app, &mut log, &batch);
                if !waiting.is_empty() {
                    let _ = app.sync();
                }
                for tx in waiting {
                    let _ = tx.send(());
                }
                if stop {
                    break;
                }
            }
            _ = tick.tick() => {
                if let Err(e) = app.sync() {
                    inner.writable.store(false, Ordering::Relaxed);
                    log.failed(0, &e);
                }
                housekeeping(&inner, &mut maintained).await;
            }
        }
    }
    if let Err(e) = app.close() {
        tracing::error!("cannot close the audit log: {e}");
    }
}

/// Writes the lines of `batch`, one `write` per run of lines of the same month.
fn write(inner: &Inner, app: &mut store::Appender, log: &mut WriteLog, batch: &[(i64, String)]) {
    let dir = inner.dir();
    let mut start = 0;
    while start < batch.len() {
        let month = batch[start].0;
        let end = start
            + batch[start..]
                .iter()
                .take_while(|(m, _)| *m == month)
                .count();
        let mut data = String::new();
        for (_, line) in &batch[start..end] {
            data.push_str(line);
            data.push('\n');
        }
        let count = end - start;
        match app.append(&dir, month, data.as_bytes()) {
            Ok(()) => {
                inner.written.fetch_add(count as u64, Ordering::Relaxed);
                inner.writable.store(true, Ordering::Relaxed);
            }
            Err(e) => {
                inner.writable.store(false, Ordering::Relaxed);
                inner.dropped.fetch_add(count as u64, Ordering::Relaxed);
                log.failed(count, &e);
            }
        }
        start = end;
    }
}

/// Once per day (and at the start): removes the files past the retention.
async fn housekeeping(inner: &Arc<Inner>, maintained: &mut Option<i64>) {
    let now = unix_ms(SystemTime::now());
    let today = day_of(now);
    if *maintained == Some(today) {
        return;
    }
    *maintained = Some(today);
    let dir = inner.dir();
    let retention = inner.config.config().settings.audit.retention_days;
    let result = tokio::task::spawn_blocking(move || store::maintain(&dir, now, retention)).await;
    match result {
        Ok(Ok(0)) => {}
        Ok(Ok(removed)) => {
            tracing::info!(removed, "removed audit log files past the retention");
        }
        Ok(Err(e)) => tracing::warn!("cannot maintain the audit log files: {e}"),
        Err(_) => {}
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn open_store(dir: &std::path::Path) -> ConfigStore {
        let path = dir.join("gammity.json");
        std::fs::write(&path, r#"{ "version": 1 }"#).unwrap();
        ConfigStore::open(&path).unwrap()
    }

    fn some_record(action: &str) -> AuditRecord {
        AuditRecord::new(&Who::file(), action, unix_ms(SystemTime::now()))
    }

    #[tokio::test]
    async fn a_full_queue_drops_records_instead_of_blocking() {
        let dir = store::tests::temp_dir("queue");
        let log = AuditLog::with_queue(open_store(&dir), 2);
        // No writer yet: two records fit, three are dropped, and nothing blocks.
        for i in 0..5 {
            log.record(&some_record(&format!("test.{i}")));
        }
        assert_eq!(log.dropped(), 3);
        assert_eq!(log.status().dropped, 3);
        // The writer starts and writes what the queue holds.
        log.start(&CancellationToken::new());
        log.flush().await;
        assert_eq!(log.written(), 2);
        assert!(log.status().writable);
        let (records, next) = log.read(store::Filter::default(), None, 10).await.unwrap();
        assert_eq!(records.len(), 2);
        assert!(next.is_none());
        log.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_unwritable_directory_is_a_flag_not_an_error() {
        let dir = store::tests::temp_dir("flag");
        let log = AuditLog::new(open_store(&dir));
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::write(dir.join("data").join("audit"), b"a file in the way").unwrap();
        log.start(&CancellationToken::new());
        log.record(&some_record("test.lost"));
        log.flush().await;
        assert!(!log.status().writable);
        assert_eq!((log.written(), log.dropped()), (0, 1));
        std::fs::remove_file(dir.join("data").join("audit")).unwrap();
        log.record(&some_record("test.kept"));
        log.flush().await;
        assert!(log.status().writable);
        assert_eq!(log.written(), 1);
        log.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_failed_login_is_recorded_once_a_minute_per_address() {
        let dir = store::tests::temp_dir("login");
        let log = AuditLog::new(open_store(&dir));
        log.start(&CancellationToken::new());
        let a: Option<IpAddr> = Some("192.0.2.1".parse().unwrap());
        let b: Option<IpAddr> = Some("192.0.2.2".parse().unwrap());
        for name in ["x", "y", "z"] {
            log.login_failed(name, a);
        }
        log.login_failed("w\u{7}ith\ncontrol", b);
        log.flush().await;
        let (records, _) = log.read(store::Filter::default(), None, 10).await.unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].actor_name.as_deref(), Some("withcontrol"));
        assert_eq!(records[1].actor_name.as_deref(), Some("x"));
        log.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn target(path: &str) -> AuditChange {
        AuditChange {
            path: path.to_owned(),
            before: None,
            after: None,
            changed: false,
        }
    }

    #[test]
    fn the_target_is_the_one_entry_all_changes_are_about() {
        assert_eq!(
            target_of(&[
                target("streams[main].enabled"),
                target("streams[main].name")
            ]),
            Some("main".to_owned())
        );
        assert_eq!(
            target_of(&[target("streams[a]"), target("streams[b]")]),
            None
        );
        assert_eq!(target_of(&[target("settings.x")]), None);
        assert_eq!(target_of(&[]), None);
    }
}
