//! Per-session viewing statistics: who watched what, for how long and how much.
//!
//! The [`SessionRegistry`](gammity_core::SessionRegistry) tells an observer ([`SessionStats`])
//! when a client session opens and when it ends. At the end the observer builds one
//! [`SessionRecord`](crate::dto::SessionRecord) and
//!
//! - hands it to one writer task through a bounded queue (never blocking the output that ended
//!   the session; a full queue drops the record and counts it), which appends it to the JSON
//!   Lines file of the day ([`store`]) and takes care of compressing and removing old days,
//! - pushes it to the exporters over a broadcast channel (webhook, InfluxDB), and
//! - counts it for Prometheus.
//!
//! The reading side ([`store::scan`], [`query::summarize`], [`csv`]) works on the files only,
//! so it also answers for days written by an earlier run of gammity.
//!
//! `settings.sessions` (read live) switches the whole thing off, sets the retention and decides
//! whether full client addresses are stored. See `docs/statistics.md`.

pub mod csv;
pub mod query;
pub mod record;
pub mod store;
pub mod zone;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use gammity_config::ConfigStore;
use gammity_config::model::{Config, SessionHookEvent};
use gammity_core::{Session, SessionEnd, SessionObserver, SessionRegistry, SessionSnapshot};
use serde::Serialize;
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::dto::SessionRecord;
use crate::hooks::session::SessionHooks;
use record::{StreamInfo, day_of, rfc3339_ms, stored_ip, unix_ms};
use store::Appender;

/// Records the writer queue holds; more are dropped (and counted) until it catches up.
const QUEUE: usize = 8192;
/// Most records written in one go.
const BATCH: usize = 512;
/// Capacity of the event channel of the exporters; a slow one misses events.
const EVENTS: usize = 1024;
/// How often the open file is synced and the day change is looked for.
const TICK: Duration = Duration::from_secs(5);
/// How long a failing write stays quiet in the log.
const WRITE_LOG_EVERY: Duration = Duration::from_secs(60);

/// A client session that started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionStart {
    /// The id the record of this session gets when it ends.
    pub id: String,
    /// Stream id. A session on a part of a stream that is transcoded inline is a session of
    /// the stream (AD-75).
    pub stream: String,
    /// The part the client watches when it is not the stream's own (primary) rendition: a
    /// rendition id or `source`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rendition: Option<String>,
    /// Output id.
    pub output: String,
    /// `http_ts`, `hls`, `dash`, `srt` or `rtmp`.
    pub protocol: String,
    /// The user or token name, if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Client address (the network only when `record_ip` is off).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    /// The known client the address belongs to (`settings.known_clients`), if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// The name the client gave itself, if it did (informational only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_claimed: Option<String>,
    /// The application the caller named (SRT stream id `a`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_app: Option<String>,
    /// Start, RFC 3339.
    pub started_at: String,
    /// Start, Unix milliseconds.
    pub started_at_ms: i64,
}

/// What the exporters hear about.
#[derive(Debug, Clone)]
pub enum SessionEvent {
    /// A session started.
    Started(Arc<SessionStart>),
    /// A session ended; its record.
    Ended(Arc<SessionRecord>),
}

/// Prometheus counters of the ended sessions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counters {
    /// Ended sessions per `(stream, protocol)`.
    pub ended: BTreeMap<(String, String), u64>,
    /// Watch time per stream, in milliseconds.
    pub watch_ms: BTreeMap<String, u64>,
    /// Ended sessions that a signed token admitted for a viewer (`sub`), per end reason.
    /// The viewer id itself is never a label.
    pub viewer_ended: BTreeMap<String, u64>,
}

enum Msg {
    Record(Box<SessionRecord>),
    /// Write what is queued, sync, and answer.
    Flush(oneshot::Sender<()>),
    /// Like `Flush`, then stop.
    Stop(oneshot::Sender<()>),
}

struct Inner {
    config: ConfigStore,
    tx: mpsc::Sender<Msg>,
    rx: Mutex<Option<mpsc::Receiver<Msg>>>,
    events: broadcast::Sender<SessionEvent>,
    dropped: AtomicU64,
    written: AtomicU64,
    write_errors: AtomicU64,
    counters: Mutex<Counters>,
    /// The country of client addresses, once the server has set it up.
    geoip: OnceLock<crate::geoip::GeoIp>,
    /// The `session_events` hooks, once the hooks run (they see sessions also when the
    /// statistics are off).
    hooks: OnceLock<Arc<SessionHooks>>,
}

/// The statistics of client sessions: the observer of the session registry, the writer of
/// the record files and the source of the events and counters. Cheap to clone.
#[derive(Clone)]
pub struct SessionStats {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for SessionStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionStats")
            .field("dropped", &self.dropped())
            .field("written", &self.written())
            .finish_non_exhaustive()
    }
}

impl SessionStats {
    /// Statistics for the sessions of a server with this config. Records only start to be
    /// written once [`SessionStats::start`] ran inside a tokio runtime.
    #[must_use]
    pub fn new(config: ConfigStore) -> Self {
        Self::with_queue(config, QUEUE)
    }

    /// [`SessionStats::new`] with a writer queue of `queue` records.
    #[must_use]
    pub(crate) fn with_queue(config: ConfigStore, queue: usize) -> Self {
        let (tx, rx) = mpsc::channel(queue);
        let (events, _) = broadcast::channel(EVENTS);
        Self {
            inner: Arc::new(Inner {
                config,
                tx,
                rx: Mutex::new(Some(rx)),
                events,
                dropped: AtomicU64::new(0),
                written: AtomicU64::new(0),
                write_errors: AtomicU64::new(0),
                counters: Mutex::new(Counters::default()),
                geoip: OnceLock::new(),
                hooks: OnceLock::new(),
            }),
        }
    }

    /// Lets the records name the country of the client address. Only the first service set
    /// counts.
    pub fn set_geoip(&self, geoip: crate::geoip::GeoIp) {
        let _ = self.inner.geoip.set(geoip);
    }

    /// Hands every session start and end to the `session_events` hooks as well. Only the
    /// first set counts.
    pub(crate) fn set_hooks(&self, hooks: Arc<SessionHooks>) {
        let _ = self.inner.hooks.set(hooks);
    }

    /// The record of a session that is still open, as it stands now (for `session.update`):
    /// built like the stored record, with the moment of the progress as its end and no end
    /// reason.
    pub(crate) fn progress_record(&self, cfg: &Config, snapshot: SessionSnapshot) -> SessionRecord {
        let end = SessionEnd {
            snapshot,
            ended_at: SystemTime::now(),
            reason: "",
        };
        self.build_record(cfg, &end)
    }

    /// Becomes the observer of `sessions` and starts the writer task. Does nothing the
    /// second time.
    pub fn start(&self, sessions: &SessionRegistry) {
        let rx = self
            .inner
            .rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(rx) = rx else { return };
        sessions.set_observer(Arc::new(self.clone()));
        tokio::spawn(run_writer(Arc::clone(&self.inner), rx));
    }

    /// The directory of the record files.
    #[must_use]
    pub fn dir(&self) -> PathBuf {
        self.inner.dir()
    }

    /// Session starts and ends, for the exporters.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.inner.events.subscribe()
    }

    /// Records dropped because the writer queue was full or a write failed.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.inner.dropped.load(Ordering::Relaxed)
    }

    /// Records written to the files since the start.
    #[must_use]
    pub fn written(&self) -> u64 {
        self.inner.written.load(Ordering::Relaxed)
    }

    /// The Prometheus counters.
    #[must_use]
    pub fn counters(&self) -> Counters {
        self.inner
            .counters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Waits until everything queued so far is written and synced.
    pub async fn flush(&self) {
        let (tx, rx) = oneshot::channel();
        if self.inner.tx.send(Msg::Flush(tx)).await.is_ok() {
            let _ = rx.await;
        }
    }

    /// Writes everything that is queued, syncs and closes the file, and stops the writer.
    /// Waits for it at most a few seconds.
    pub async fn shutdown(&self) {
        let (tx, rx) = oneshot::channel();
        if self.inner.tx.send(Msg::Stop(tx)).await.is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(5), rx).await;
        }
    }
}

impl Inner {
    fn dir(&self) -> PathBuf {
        let cfg = self.config.config();
        crate::routes::image::data_dir(&cfg, self.config.path()).join(store::SUBDIR)
    }
}

impl SessionStats {
    /// The stream and part a session on lowered stream `id` is counted under: the parent
    /// stream and the part for a session on a hidden part of a stream that is transcoded
    /// inline (AD-75), else the stream itself.
    fn attribute(&self, id: &str) -> (String, Option<String>) {
        let facade = crate::inline_facade::Facade::new(self.inner.config.effective_state());
        match facade.session_scope(id) {
            Some((parent, part)) => (parent, Some(part)),
            None => (id.to_owned(), None),
        }
    }
}

impl SessionStats {
    /// The record of `end`: attributed to the stream (AD-75), with its name and the country.
    fn build_record(&self, cfg: &Config, end: &SessionEnd) -> SessionRecord {
        let settings = &cfg.settings.sessions;
        let (stream, rendition) = self.attribute(end.snapshot.stream.as_str());
        let info = cfg
            .stream(&stream)
            .map(|s| StreamInfo {
                name: s.name.clone(),
            })
            .unwrap_or_default();
        let mut record = record::build(end, &info, settings.record_ip);
        record.stream = stream;
        record.rendition = rendition;
        // Looked up in the full address, also when only its network is stored.
        record.country = self
            .inner
            .geoip
            .get()
            .zip(end.snapshot.remote)
            .and_then(|(geoip, remote)| geoip.lookup(remote.ip()));
        record
    }
}

impl SessionObserver for SessionStats {
    fn opened(&self, session: &Session) {
        let cfg = self.inner.config.config();
        let settings = &cfg.settings.sessions;
        let hooks = self
            .inner
            .hooks
            .get()
            .filter(|h| h.wants(SessionHookEvent::Start));
        let exported = settings.enabled && self.inner.events.receiver_count() > 0;
        if !exported && hooks.is_none() {
            return;
        }
        let started_ms = unix_ms(session.started_at());
        let (stream, rendition) = self.attribute(session.stream().as_str());
        let start = SessionStart {
            id: format!("{started_ms}-{}", session.id()),
            stream,
            rendition,
            output: session.output().to_string(),
            protocol: session.protocol().as_str().to_owned(),
            user: session.user().filter(|u| !u.is_empty()).map(str::to_owned),
            ip: session
                .remote()
                .map(|a| stored_ip(a.ip(), settings.record_ip)),
            client: session.client(),
            client_claimed: session.client_claimed().map(str::to_owned),
            client_app: session.client_app().map(str::to_owned),
            started_at: rfc3339_ms(started_ms),
            started_at_ms: started_ms,
        };
        if let Some(hooks) = hooks {
            hooks.started(&cfg, &start);
        }
        if exported {
            let _ = self
                .inner
                .events
                .send(SessionEvent::Started(Arc::new(start)));
        }
    }

    fn ended(&self, end: &SessionEnd) {
        let cfg = self.inner.config.config();
        let enabled = cfg.settings.sessions.enabled;
        let hooks = self
            .inner
            .hooks
            .get()
            .filter(|h| h.wants(SessionHookEvent::End));
        if !enabled && hooks.is_none() {
            return;
        }
        let record = self.build_record(&cfg, end);
        if let Some(hooks) = hooks {
            hooks.ended(&cfg, &record);
        }
        if !enabled {
            return;
        }
        {
            let mut c = self
                .inner
                .counters
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *c.ended
                .entry((record.stream.clone(), record.protocol.clone()))
                .or_default() += 1;
            *c.watch_ms.entry(record.stream.clone()).or_default() +=
                u64::try_from(end.snapshot.age.as_millis()).unwrap_or(u64::MAX);
            if record.viewer.is_some() {
                *c.viewer_ended.entry(end.reason.to_owned()).or_default() += 1;
            }
        }
        let record = Arc::new(record);
        let _ = self
            .inner
            .events
            .send(SessionEvent::Ended(Arc::clone(&record)));
        // A queue that is full (or a writer that is gone) loses the record, never the output.
        if self
            .inner
            .tx
            .try_send(Msg::Record(Box::new((*record).clone())))
            .is_err()
        {
            self.inner.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Logs a failing write now and then, not for every record.
#[derive(Debug, Default)]
struct WriteLog {
    last: Option<Instant>,
}

impl WriteLog {
    fn failed(&mut self, lost: usize, error: &std::io::Error) {
        if self.last.is_none_or(|t| t.elapsed() >= WRITE_LOG_EVERY) {
            tracing::warn!(lost, "cannot write the session records: {error}");
            self.last = Some(Instant::now());
        }
    }
}

async fn run_writer(inner: Arc<Inner>, mut rx: mpsc::Receiver<Msg>) {
    let mut app = Appender::new();
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut maintained: Option<i64> = None;
    let mut log = WriteLog::default();
    housekeeping(&inner, &mut app, &mut maintained).await;
    loop {
        tokio::select! {
            msg = rx.recv() => {
                let Some(first) = msg else { break };
                let mut buf = String::new();
                let mut count = 0usize;
                let mut waiting: Vec<oneshot::Sender<()>> = Vec::new();
                let mut stop = false;
                let mut next = Some(first);
                while let Some(m) = next.take() {
                    match m {
                        Msg::Record(r) => {
                            if let Ok(line) = serde_json::to_string(&*r) {
                                buf.push_str(&line);
                                buf.push('\n');
                                count += 1;
                            }
                        }
                        Msg::Flush(tx) => waiting.push(tx),
                        Msg::Stop(tx) => {
                            waiting.push(tx);
                            stop = true;
                        }
                    }
                    if count < BATCH && !stop {
                        next = rx.try_recv().ok();
                    }
                }
                if count > 0 {
                    write(&inner, &mut app, &mut log, buf.as_bytes(), count);
                }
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
                    tracing::warn!("cannot sync the session records: {e}");
                }
                housekeeping(&inner, &mut app, &mut maintained).await;
            }
        }
    }
    if let Err(e) = app.close() {
        tracing::warn!("cannot close the session records: {e}");
    }
}

fn write(inner: &Inner, app: &mut Appender, log: &mut WriteLog, data: &[u8], count: usize) {
    let day = day_of(unix_ms(SystemTime::now()));
    match app.append(&inner.dir(), day, data) {
        Ok(()) => {
            inner.written.fetch_add(count as u64, Ordering::Relaxed);
        }
        Err(e) => {
            inner.write_errors.fetch_add(1, Ordering::Relaxed);
            inner.dropped.fetch_add(count as u64, Ordering::Relaxed);
            log.failed(count, &e);
        }
    }
}

/// Once per day (and at the start): closes the file of a day that is over, compresses the
/// days before today and removes the ones past the retention.
async fn housekeeping(inner: &Arc<Inner>, app: &mut Appender, maintained: &mut Option<i64>) {
    let today = day_of(unix_ms(SystemTime::now()));
    if *maintained == Some(today) {
        return;
    }
    *maintained = Some(today);
    if app.open_day().is_some_and(|d| d < today)
        && let Err(e) = app.close()
    {
        tracing::warn!("cannot close the session file of the last day: {e}");
    }
    let dir = inner.dir();
    let retention = inner.config.config().settings.sessions.retention_days;
    let result = tokio::task::spawn_blocking(move || store::maintain(&dir, today, retention)).await;
    match result {
        Ok(Ok(done)) if done != store::Maintenance::default() => {
            tracing::info!(
                compressed = done.gzipped,
                removed = done.deleted,
                "session record files tidied up"
            );
        }
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::warn!("cannot tidy up the session record files: {e}"),
        Err(e) => tracing::warn!("the session file maintenance failed: {e}"),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use gammity_core::{NewSession, OutputId, SessionProtocol, StreamId};
    use testutil::temp_dir;
    use tokio_util::sync::CancellationToken;

    fn new_session(stream: &str, root: &CancellationToken) -> NewSession {
        NewSession {
            stream: StreamId::new(stream),
            output: OutputId::new("ts"),
            remote: Some("203.0.113.5:4000".parse().unwrap()),
            user_agent: Some("VLC".into()),
            protocol: SessionProtocol::HttpTs,
            peer_info: None,
            user: Some("ann".into()),
            query: Vec::new(),
            parent_cancel: root.clone(),
        }
    }

    fn store(dir: &std::path::Path, settings: &str) -> ConfigStore {
        let path = dir.join("gammity.json");
        std::fs::write(
            &path,
            format!(
                r#"{{ "version": 1, "settings": {{ {settings} }},
                   "streams": [{{ "id": "news", "name": "News",
                     "inputs": [{{ "type": "file", "id": "f", "path": "/x.ts" }}] }}] }}"#
            ),
        )
        .unwrap();
        ConfigStore::open(&path).unwrap()
    }

    fn lines(dir: &std::path::Path) -> Vec<String> {
        let mut out = Vec::new();
        for f in store::list_days(&dir.join("data").join(store::SUBDIR)) {
            out.extend(
                std::fs::read_to_string(f.path)
                    .unwrap()
                    .lines()
                    .map(str::to_owned),
            );
        }
        out
    }

    #[tokio::test]
    async fn a_full_queue_drops_and_counts_and_never_blocks_the_output() {
        let dir = temp_dir("queue");
        let stats = SessionStats::with_queue(store(&dir, ""), 2);
        let registry = SessionRegistry::new();
        registry.set_observer(Arc::new(stats.clone()));
        let root = CancellationToken::new();
        // Five sessions end before a writer runs: two fit in the queue, three are dropped.
        for _ in 0..5 {
            drop(registry.open(new_session("news", &root), None).unwrap());
        }
        assert_eq!(stats.dropped(), 3);
        // The writer starts and writes what the queue holds.
        stats.start(&registry);
        stats.flush().await;
        assert_eq!(stats.written(), 2);
        assert_eq!(lines(&dir).len(), 2);
        let c = stats.counters();
        // The counters count every ended session, also the ones whose record was dropped.
        assert_eq!(c.ended[&("news".to_owned(), "http_ts".to_owned())], 5);
        stats.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_session_becomes_an_event_a_counter_and_one_line() {
        let dir = temp_dir("events");
        let stats = SessionStats::new(store(&dir, r#""sessions": { "record_ip": false }"#));
        let registry = SessionRegistry::new();
        stats.start(&registry);
        let mut events = stats.subscribe();
        let root = CancellationToken::new();
        let guard = registry.open(new_session("news", &root), None).unwrap();
        guard.session().bytes_sent.add(777);
        let id = guard.session().id();
        drop(guard);
        stats.flush().await;

        let Ok(SessionEvent::Started(start)) = events.try_recv() else {
            panic!("a start event first");
        };
        assert_eq!(start.stream, "news");
        assert_eq!(start.ip.as_deref(), Some("203.0.113.0"));
        let Ok(SessionEvent::Ended(end)) = events.try_recv() else {
            panic!("then the end");
        };
        assert_eq!(end.id, start.id);
        assert!(end.id.ends_with(&format!("-{id}")));
        assert_eq!(end.bytes, 777);
        assert_eq!(end.stream_name.as_deref(), Some("News"));

        let written = lines(&dir);
        assert_eq!(written.len(), 1);
        let parsed: SessionRecord = serde_json::from_str(&written[0]).unwrap();
        assert_eq!(parsed, *end);
        assert_eq!(stats.counters().watch_ms.len(), 1);
        stats.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_record_names_the_country_also_when_only_the_network_is_stored() {
        let dir = temp_dir("country");
        std::fs::write(
            dir.join("c.mmdb"),
            crate::geoip::testdb::build(&crate::geoip::testdb::nets_a(), 6, 1),
        )
        .unwrap();
        let config = store(
            &dir,
            r#""sessions": { "record_ip": false }, "geoip": { "enabled": true, "path": "c.mmdb" }"#,
        );
        let geoip = crate::geoip::GeoIp::new(config.clone());
        geoip.refresh().await;
        let stats = SessionStats::new(config);
        stats.set_geoip(geoip);
        let registry = SessionRegistry::new();
        stats.start(&registry);
        let mut events = stats.subscribe();
        let root = CancellationToken::new();
        // 203.0.113.5 is listed as NL; the second session has no address in the database.
        drop(registry.open(new_session("news", &root), None).unwrap());
        let mut other = new_session("news", &root);
        other.remote = Some("8.8.8.8:4000".parse().unwrap());
        drop(registry.open(other, None).unwrap());
        stats.flush().await;
        let mut ended = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let SessionEvent::Ended(r) = event {
                ended.push((r.ip.clone(), r.country.clone()));
            }
        }
        assert_eq!(
            ended,
            [
                (Some("203.0.113.0".to_owned()), Some("NL".to_owned())),
                (Some("8.8.8.0".to_owned()), None)
            ]
        );
        stats.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_session_on_a_part_of_an_inline_stream_is_a_session_of_the_stream() {
        let dir = temp_dir("inline");
        let path = dir.join("gammity.json");
        std::fs::write(
            &path,
            r#"{ "version": 1, "streams": [{ "id": "tv", "name": "TV",
                 "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }],
                 "transcode": { "renditions": [
                   { "id": "hd", "video": { "codec": "h264", "height": 720, "bitrate_kbps": 2000 } },
                   { "id": "sd", "video": { "codec": "h264", "height": 360, "bitrate_kbps": 800 } }
                 ] } }] }"#,
        )
        .unwrap();
        let stats = SessionStats::new(ConfigStore::open(&path).unwrap());
        let registry = SessionRegistry::new();
        stats.start(&registry);
        let mut events = stats.subscribe();
        let root = CancellationToken::new();
        // The stream itself, another rendition and the untranscoded source part.
        for stream in ["tv", "tv~sd", "tv~source"] {
            drop(registry.open(new_session(stream, &root), None).unwrap());
        }
        stats.flush().await;

        let mut started = Vec::new();
        let mut ended = Vec::new();
        while let Ok(event) = events.try_recv() {
            match event {
                SessionEvent::Started(s) => started.push((s.stream.clone(), s.rendition.clone())),
                SessionEvent::Ended(r) => {
                    ended.push((r.stream.clone(), r.rendition.clone(), r.stream_name.clone()));
                }
            }
        }
        let tv = |rendition: Option<&str>| ("tv".to_owned(), rendition.map(str::to_owned));
        assert_eq!(started, [tv(None), tv(Some("sd")), tv(Some("source"))]);
        assert_eq!(
            ended,
            [
                ("tv".to_owned(), None, Some("TV".to_owned())),
                (
                    "tv".to_owned(),
                    Some("sd".to_owned()),
                    Some("TV".to_owned())
                ),
                (
                    "tv".to_owned(),
                    Some("source".to_owned()),
                    Some("TV".to_owned())
                ),
            ]
        );
        // The records are written under the stream, the part in `rendition`.
        let written = lines(&dir);
        assert_eq!(written.len(), 3);
        assert!(written.iter().all(|l| !l.contains('~')), "{written:?}");
        let parsed: Vec<SessionRecord> = written
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(parsed[1].rendition.as_deref(), Some("sd"));
        assert_eq!(parsed[0].rendition, None);
        // The counters of Prometheus group them under the stream.
        let c = stats.counters();
        assert_eq!(c.ended[&("tv".to_owned(), "http_ts".to_owned())], 3);
        assert_eq!(c.watch_ms.keys().collect::<Vec<_>>(), ["tv"]);
        stats.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn disabled_statistics_stay_silent() {
        let dir = temp_dir("off");
        let stats = SessionStats::new(store(&dir, r#""sessions": { "enabled": false }"#));
        let registry = SessionRegistry::new();
        stats.start(&registry);
        let mut events = stats.subscribe();
        let root = CancellationToken::new();
        drop(registry.open(new_session("news", &root), None).unwrap());
        stats.flush().await;
        assert!(events.try_recv().is_err());
        assert_eq!(stats.written(), 0);
        assert!(stats.counters().ended.is_empty());
        // The data directory exists (the config versions live there); the sessions do not.
        assert!(!dir.join("data").join(store::SUBDIR).exists());
        stats.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Helpers shared by the tests of this module.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod testutil {
    use super::record::rfc3339_ms;
    use crate::dto::SessionRecord;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    pub(crate) const DAY: i64 = 86_400_000;

    static N: AtomicU32 = AtomicU32::new(0);

    /// A fresh empty directory.
    pub(crate) fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gammity-sessions-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A record that ended at `ended_ms` after `secs` seconds.
    pub(crate) fn record(stream: &str, user: &str, ended_ms: i64, secs: u64) -> SessionRecord {
        let start = ended_ms - i64::try_from(secs * 1000).unwrap();
        SessionRecord {
            id: format!("{start}-1"),
            stream: stream.into(),
            rendition: None,
            stream_name: None,
            output: "ts".into(),
            protocol: "http_ts".into(),
            user: (!user.is_empty()).then(|| user.to_owned()),
            ip: Some("203.0.113.9".into()),
            user_agent: None,
            started_at: rfc3339_ms(start),
            ended_at: rfc3339_ms(ended_ms),
            duration_s: secs,
            bytes: 1000,
            end_reason: "client_closed".into(),
            viewer: None,
            client: None,
            client_claimed: None,
            client_app: None,
            country: None,
        }
    }

    /// The line of a record, with its newline.
    pub(crate) fn line(r: &SessionRecord) -> Vec<u8> {
        let mut v = serde_json::to_vec(r).unwrap();
        v.push(b'\n');
        v
    }
}
