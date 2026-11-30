//! [`CamService`]: control words from newcamd softcams for every input that descrambles with
//! `descramble.type = "cam"`.
//!
//! One service per process, started only when `softcam[]` is not empty. It holds one
//! [`CamClient`] per enabled softcam, shared by all streams that use it, or with `split_cam`
//! one connection per input. Each input gets a [`CamProvider`] (the [`KeyProvider`] of its
//! descramble stage). The provider never blocks: ECMs, EMMs and events go to the service task
//! with `try_send`, and the task writes the answers into the input's [`KeySlot`]s.
//!
//! - **Key slots**: one per group of elementary streams that share an ECM (normally one per
//!   program). The control words of an answer are written as even and odd half; the slot keeps
//!   a half that did not change, and an all-zero half counts as "not given".
//! - **ECM choice**: the candidates of a slot are its ECM streams in PMT order whose CAID one of
//!   the connected softcams accepts (its `caid`, else the CAID of its card); the first is used,
//!   and after an empty answer the next. Only ECMs of the chosen candidate are sent.
//! - **`skip_ecm`**: the first N ECMs after the input goes on air are not sent.
//! - **[`CwCache`]**: answers per (CAID, ECM hash) for 60 s; a request that is already in
//!   flight is not sent again: whoever asks joins it. Two streams with the same service make
//!   one request per ECM.
//! - **Failover** over the input's `cams[]`: requests go to the first connected softcam whose
//!   CAID fits; after three failures in a row (time-outs or empty answers) or a lost
//!   connection the next one takes over, and an earlier one is used again once it has been
//!   connected for 30 s (and not failed in that time). A failed request is retried at once on
//!   the softcam then in charge, as long as its ECM is still the current one.
//! - **EMM** (softcam `emm: true`): EMMs of the card's CAID, deduplicated and limited to 20 per
//!   second per input, only to the softcam the input descrambles with now, and only when the
//!   card accepts updates.
//! - A wrong key (the stage reports it) drops the cached answer and asks again.
//! - An ECM that could not be asked (no softcam connected, or every retry failed) is asked
//!   again every 250 ms, so a softcam that (re)connects serves the running cryptoperiod
//!   instead of waiting for the next ECM.
//!
//! Inputs that are not on air send nothing: the stage only taps the input on air (CAS-AD-7).
//! Control words, ECM and EMM content never appear in logs (CAS-AD-10).

pub mod cache;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use arc_swap::ArcSwapOption;
use gammity_config::model::Softcam;
use gammity_core::stream::stages::{EcmStream, EmmStream, ProgramPlan};
use gammity_csa::{Key, KeyPair};
use serde::Serialize;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

pub use cache::{CwCache, EcmKey};

use crate::key::{KeyProvider, KeyRouting, KeySlot};
use crate::newcamd::{
    self, CamClient, CamState, CamStatsSnapshot, ClientConfig, EcmJob, EcmOutcome, EcmReply, Route,
    SessionConfig,
};

/// Tunables of the service (the defaults are the documented behaviour; tests shorten them).
#[derive(Debug, Clone)]
pub struct CamOptions {
    /// An earlier softcam is used again once connected (and not failed) this long.
    pub return_after: Duration,
    /// Failures in a row after which the next softcam takes over.
    pub fails_to_switch: u32,
    /// How long cached control words stay usable.
    pub cache_ttl: Duration,
    /// Keepalive interval of idle connections.
    pub keepalive: Duration,
    /// EMMs per second and input at most.
    pub emm_per_second: u32,
}

impl Default for CamOptions {
    fn default() -> Self {
        Self {
            return_after: Duration::from_secs(30),
            fails_to_switch: 3,
            cache_ttl: cache::CACHE_TTL,
            keepalive: Duration::from_secs(30),
            emm_per_second: 20,
        }
    }
}

/// What a `cam` input asks of the service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CamInputSpec {
    /// Stream id (for status and logs).
    pub stream: String,
    /// Input id (for status and logs).
    pub input: String,
    /// Softcam ids in order of preference.
    pub cams: Vec<String>,
    /// ECMs not sent after the input goes on air.
    pub skip_ecm: u32,
    /// Forward EMMs (one of its softcams has `emm: true`).
    pub emm: bool,
}

/// Counters of one input's softcam use.
#[derive(Debug, Default)]
pub struct CamInputStats {
    requests: AtomicU64,
    ok: AtomicU64,
    empty: AtomicU64,
    timeouts: AtomicU64,
    failed: AtomicU64,
    cache_hits: AtomicU64,
    joined: AtomicU64,
    skipped: AtomicU64,
    no_cam: AtomicU64,
    dropped: AtomicU64,
    emm_sent: AtomicU64,
    cam_switches: AtomicU64,
    last_ms: AtomicU64,
    /// ECM in charge: bit 32 set when known, CAID in bits 16..32, PID in bits 0..16.
    ecm: AtomicU64,
    active: ArcSwapOption<String>,
}

/// A copy of [`CamInputStats`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct CamInputSnapshot {
    /// Requests sent to a softcam (retries included).
    pub requests: u64,
    /// Answers with control words (cache hits included).
    pub ok: u64,
    /// Empty answers.
    pub empty: u64,
    /// Requests that timed out.
    pub timeouts: u64,
    /// Requests lost to a connection that went down, or refused.
    pub failed: u64,
    /// ECMs answered from the cache.
    pub cache_hits: u64,
    /// ECMs that joined a request already in flight.
    pub joined: u64,
    /// ECMs not sent because of `skip_ecm`.
    pub skipped: u64,
    /// ECMs without a connected softcam that fits.
    pub no_cam: u64,
    /// ECMs and EMMs lost because the service queue was full.
    pub dropped: u64,
    /// EMMs forwarded.
    pub emm_sent: u64,
    /// Changes of the softcam in charge.
    pub cam_switches: u64,
    /// Response time of the last answer, in ms.
    pub last_ms: Option<u64>,
    /// The softcam in charge.
    pub active_cam: Option<String>,
    /// ECM PID of the last answer written into a key slot.
    pub ecm_pid: Option<u16>,
    /// CAID of that ECM.
    pub caid: Option<u16>,
}

fn inc(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

impl CamInputStats {
    /// A copy of the counters.
    pub fn snapshot(&self) -> CamInputSnapshot {
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        let last = get(&self.last_ms);
        let ecm = get(&self.ecm);
        let known = ecm & (1 << 32) != 0;
        CamInputSnapshot {
            requests: get(&self.requests),
            ok: get(&self.ok),
            empty: get(&self.empty),
            timeouts: get(&self.timeouts),
            failed: get(&self.failed),
            cache_hits: get(&self.cache_hits),
            joined: get(&self.joined),
            skipped: get(&self.skipped),
            no_cam: get(&self.no_cam),
            dropped: get(&self.dropped),
            emm_sent: get(&self.emm_sent),
            cam_switches: get(&self.cam_switches),
            last_ms: (last > 0).then(|| last - 1),
            active_cam: self.active.load_full().map(|s| (*s).clone()),
            ecm_pid: known.then_some((ecm & 0xFFFF) as u16),
            caid: known.then_some(((ecm >> 16) & 0xFFFF) as u16),
        }
    }
}

/// State of one softcam for the API.
#[derive(Debug, Clone, Serialize)]
pub struct SoftcamSnapshot {
    /// Softcam id.
    pub id: String,
    /// Connection state (of the shared connection; with `split_cam` of the first one).
    pub state: Option<CamState>,
    /// Number of connections (more than one with `split_cam`).
    pub connections: usize,
    /// CAID of the card.
    pub caid: Option<u16>,
    /// Provider idents of the card.
    pub providers: Vec<u32>,
    /// Counters (summed over the connections).
    pub stats: CamStatsSnapshot,
    /// Last error (also a configuration problem such as an unusable `des_key`).
    pub last_error: Option<String>,
}

/// One elementary-stream group of a program and its ECM candidates.
#[derive(Debug)]
struct Group {
    id: u64,
    es: Vec<u16>,
    slot: KeySlot,
    /// ECM streams in PMT order.
    candidates: Vec<Candidate>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
    pid: u16,
    caid: u16,
    provider: u32,
}

#[derive(Debug, Default)]
struct Routing {
    sid: u16,
    /// ECM PID -> group.
    by_pid: Vec<(u16, Arc<Group>)>,
}

enum Ctl {
    Register(u64, CamInputSpec, Arc<CamInputStats>),
    Activate(u64),
    BadKey(u64, KeySlot),
    Detach(u64),
    Reconfigure(Vec<Softcam>),
    Reconnect(String),
}

enum Work {
    Ecm {
        input: u64,
        group: Arc<Group>,
        pid: u16,
        route: Route,
        section: Vec<u8>,
    },
    Emm {
        input: u64,
        caid: u16,
        section: Vec<u8>,
    },
}

/// Capacity of the queue from the packet path to the service task.
const WORK_QUEUE: usize = 4096;

/// How often an ECM that could not be asked is tried again.
const STALL_RETRY: Duration = Duration::from_millis(250);

/// The [`KeyProvider`] of one `cam` input; see the [module docs](self).
pub struct CamProvider {
    id: u64,
    emm: bool,
    work: mpsc::Sender<Work>,
    ctl: mpsc::UnboundedSender<Ctl>,
    next: Arc<AtomicU64>,
    routing: ArcSwapOption<Routing>,
    groups: Mutex<Vec<Arc<Group>>>,
    stats: Arc<CamInputStats>,
}

impl fmt::Debug for CamProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CamProvider")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Drop for CamProvider {
    fn drop(&mut self) {
        let _ = self.ctl.send(Ctl::Detach(self.id));
    }
}

impl CamProvider {
    /// Counters of this input.
    pub fn stats(&self) -> &Arc<CamInputStats> {
        &self.stats
    }

    /// The key slots in use (one per elementary-stream group).
    pub fn slots(&self) -> Vec<KeySlot> {
        lock(&self.groups).iter().map(|g| g.slot.clone()).collect()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The provider id in the private data of a CA descriptor: two or three bytes, big endian
/// (common practice; anything else counts as "none").
fn provider_of(private: &[u8]) -> u32 {
    match private {
        [a, b] => (u32::from(*a) << 8) | u32::from(*b),
        [a, b, c] => (u32::from(*a) << 16) | (u32::from(*b) << 8) | u32::from(*c),
        _ => 0,
    }
}

impl KeyProvider for CamProvider {
    fn routing(&self, plan: Option<&ProgramPlan>) -> KeyRouting {
        let Some((plan, ca)) = plan.and_then(|p| p.ca.as_ref().map(|ca| (p, ca))) else {
            return KeyRouting::default();
        };
        let sid = plan.input.as_ref().map_or(0, |i| i.pmt.program_number);
        // Group the ECM streams by the elementary streams they cover.
        let mut wanted: Vec<(Vec<u16>, Vec<Candidate>)> = Vec::new();
        for e in &ca.ecm {
            let mut es = e.es_pids.clone();
            es.sort_unstable();
            es.dedup();
            let cand = Candidate {
                pid: e.pid,
                caid: e.caid,
                provider: provider_of(&e.private),
            };
            match wanted.iter_mut().find(|(g, _)| *g == es) {
                Some((_, c)) => c.push(cand),
                None => wanted.push((es, vec![cand])),
            }
        }
        let mut groups = lock(&self.groups);
        let old = std::mem::take(&mut *groups);
        for (es, candidates) in wanted {
            let (id, slot) = match old.iter().find(|g| g.es == es) {
                Some(g) => (g.id, g.slot.clone()),
                None => (self.next.fetch_add(1, Ordering::Relaxed), KeySlot::new()),
            };
            groups.push(Arc::new(Group {
                id,
                es,
                slot,
                candidates,
            }));
        }
        let routing = Routing {
            sid,
            by_pid: groups
                .iter()
                .flat_map(|g| g.candidates.iter().map(move |c| (c.pid, Arc::clone(g))))
                .collect(),
        };
        self.routing.store(Some(Arc::new(routing)));
        KeyRouting {
            default: (groups.len() == 1).then(|| groups[0].slot.clone()),
            per_pid: groups
                .iter()
                .flat_map(|g| g.es.iter().map(move |&pid| (pid, g.slot.clone())))
                .collect(),
        }
    }

    fn on_activate(&self) {
        let _ = self.ctl.send(Ctl::Activate(self.id));
    }

    fn wants_ecm(&self) -> bool {
        true
    }

    fn on_ecm(&self, ecm: &EcmStream, section: &[u8]) {
        let Some(routing) = self.routing.load_full() else {
            return;
        };
        let Some((_, group)) = routing.by_pid.iter().find(|(pid, _)| *pid == ecm.pid) else {
            return;
        };
        let route = Route {
            sid: routing.sid,
            caid: ecm.caid,
            provider: provider_of(&ecm.private),
        };
        let work = Work::Ecm {
            input: self.id,
            group: Arc::clone(group),
            pid: ecm.pid,
            route,
            section: section.to_vec(),
        };
        if self.work.try_send(work).is_err() {
            inc(&self.stats.dropped);
        }
    }

    fn wants_emm(&self) -> bool {
        self.emm
    }

    fn on_emm(&self, emm: &EmmStream, section: &[u8]) {
        let work = Work::Emm {
            input: self.id,
            caid: emm.caid,
            section: section.to_vec(),
        };
        if self.work.try_send(work).is_err() {
            inc(&self.stats.dropped);
        }
    }

    fn on_bad_key(&self, slot: &KeySlot) {
        let _ = self.ctl.send(Ctl::BadKey(self.id, slot.clone()));
    }
}

/// Per softcam: its config, the shared connection and the split ones.
#[derive(Debug, Default)]
struct Registry {
    configs: HashMap<String, Softcam>,
    shared: HashMap<String, CamClient>,
    split: HashMap<(u64, String), CamClient>,
    errors: HashMap<String, String>,
}

/// The connection settings of a softcam, or why it cannot be used.
fn client_config(s: &Softcam, opts: &CamOptions) -> Result<ClientConfig, String> {
    let password = s
        .password
        .resolve()
        .map_err(|e| format!("password: {e}"))?
        .into_owned();
    // Without a key of its own the softcam uses the standard newcamd key.
    let des = match &s.des_key {
        Some(key) => key.resolve().map_err(|e| format!("des_key: {e}"))?,
        None => std::borrow::Cow::Borrowed(gammity_config::model::DEFAULT_NEWCAMD_DES_KEY),
    };
    let des_key = newcamd::parse_des_key(&des).ok_or("des_key: not 28 hex digits")?;
    Ok(ClientConfig {
        id: s.id.clone(),
        host: s.host.clone(),
        port: s.port,
        session: SessionConfig {
            user: s.user.clone(),
            password,
            des_key,
            client_id: 0,
        },
        connect_timeout: Duration::from_secs(u64::from(s.timeout_s.max(1))),
        ecm_timeout: Duration::from_millis(u64::from(s.ecm_timeout_ms.max(100))),
        reconnect_delay: Duration::from_millis(u64::from(s.reconnect_delay_s) * 1000).max(
            // `0` means "as soon as possible", not a tight loop.
            Duration::from_millis(200),
        ),
        keepalive: opts.keepalive,
    })
}

struct Shared {
    ctl: mpsc::UnboundedSender<Ctl>,
    work: mpsc::Sender<Work>,
    registry: Arc<Mutex<Registry>>,
    next: Arc<AtomicU64>,
    cancel: CancellationToken,
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// The softcam service; see the [module docs](self). Cloning shares it; when the last clone
/// is dropped the service stops.
#[derive(Clone)]
pub struct CamService {
    shared: Arc<Shared>,
}

impl fmt::Debug for CamService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CamService").finish_non_exhaustive()
    }
}

impl CamService {
    /// Starts the service with `softcams` (needs a tokio runtime).
    pub fn start(softcams: &[Softcam], opts: CamOptions) -> Self {
        let (ctl, ctl_rx) = mpsc::unbounded_channel();
        let (work, work_rx) = mpsc::channel(WORK_QUEUE);
        let (reply_tx, reply_rx) = mpsc::unbounded_channel();
        let registry = Arc::new(Mutex::new(Registry::default()));
        let next = Arc::new(AtomicU64::new(1));
        let cancel = CancellationToken::new();
        let task = Task {
            cache: CwCache::new(opts.cache_ttl),
            opts,
            registry: Arc::clone(&registry),
            next: Arc::clone(&next),
            ctl_rx,
            work_rx,
            reply_rx,
            reply_tx,
            inputs: HashMap::new(),
            inflight: HashMap::new(),
            jobs: HashMap::new(),
            cancel: cancel.clone(),
        };
        tokio::spawn(task.run());
        let svc = Self {
            shared: Arc::new(Shared {
                ctl,
                work,
                registry,
                next,
                cancel,
            }),
        };
        svc.apply(softcams);
        svc
    }

    /// Takes a new `softcam[]`: changed entries reconnect, removed ones close, new ones
    /// connect. Streams keep running (their providers look softcams up by id).
    pub fn apply(&self, softcams: &[Softcam]) {
        let _ = self.shared.ctl.send(Ctl::Reconfigure(softcams.to_vec()));
    }

    /// Drops the connection(s) of softcam `id` and connects again.
    pub fn reconnect(&self, id: &str) {
        let _ = self.shared.ctl.send(Ctl::Reconnect(id.to_owned()));
    }

    /// The key provider for one input.
    pub fn provider(&self, spec: CamInputSpec) -> Arc<CamProvider> {
        let id = self.shared.next.fetch_add(1, Ordering::Relaxed);
        let stats = Arc::new(CamInputStats::default());
        let emm = spec.emm;
        let _ = self
            .shared
            .ctl
            .send(Ctl::Register(id, spec, Arc::clone(&stats)));
        Arc::new(CamProvider {
            id,
            emm,
            work: self.shared.work.clone(),
            ctl: self.shared.ctl.clone(),
            next: Arc::clone(&self.shared.next),
            routing: ArcSwapOption::empty(),
            groups: Mutex::new(Vec::new()),
            stats,
        })
    }

    /// State of every configured softcam, in id order.
    pub fn softcams(&self) -> Vec<SoftcamSnapshot> {
        let reg = lock(&self.shared.registry);
        let mut ids: Vec<&String> = reg.configs.keys().collect();
        ids.sort();
        ids.into_iter()
            .map(|id| {
                let clients: Vec<&CamClient> = reg
                    .shared
                    .get(id)
                    .into_iter()
                    .chain(
                        reg.split
                            .iter()
                            .filter(|((_, c), _)| c == id)
                            .map(|(_, c)| c),
                    )
                    .collect();
                let first = clients.first().map(|c| c.status());
                let mut stats = CamStatsSnapshot::default();
                for c in &clients {
                    let s = c.stats().snapshot();
                    stats.connects += s.connects;
                    stats.ecm_requests += s.ecm_requests;
                    stats.ecm_ok += s.ecm_ok;
                    stats.ecm_empty += s.ecm_empty;
                    stats.ecm_timeouts += s.ecm_timeouts;
                    stats.emm_sent += s.emm_sent;
                    stats.last_ms = stats.last_ms.or(s.last_ms);
                    stats.avg_ms = stats.avg_ms.or(s.avg_ms);
                    stats.p95_ms = stats.p95_ms.max(s.p95_ms);
                }
                let card = first.as_ref().and_then(|s| s.card.clone());
                SoftcamSnapshot {
                    id: id.clone(),
                    state: first.as_ref().map(|s| s.state),
                    connections: clients.len(),
                    caid: card.as_ref().map(|c| c.caid),
                    providers: card
                        .as_ref()
                        .map(|c| c.providers.iter().map(|p| p.ident).collect())
                        .unwrap_or_default(),
                    stats,
                    last_error: reg
                        .errors
                        .get(id)
                        .cloned()
                        .or_else(|| first.and_then(|s| s.last_error)),
                }
            })
            .collect()
    }

    /// Stops the service and its connections.
    pub fn shutdown(&self) {
        self.shared.cancel.cancel();
        let mut reg = lock(&self.shared.registry);
        reg.shared.clear();
        reg.split.clear();
    }
}

#[derive(Debug)]
struct Latest {
    key: EcmKey,
    route: Route,
    section: Arc<[u8]>,
}

#[derive(Debug)]
struct GroupState {
    group: Arc<Group>,
    /// Index of the candidate in charge among those that fit.
    rank: usize,
    /// Newest ECM per candidate PID.
    latest: HashMap<u16, Latest>,
    /// The last few ECMs of the candidate in charge (answers to older ones are stale).
    recent: VecDeque<EcmKey>,
    /// The ECM whose answer is in the slot.
    applied: Option<EcmKey>,
    /// The current ECM could not be asked (no softcam, or every attempt failed); it is asked
    /// again when a softcam can take it.
    stalled: bool,
}

/// An ECM to ask for: key, route and section.
type Current = (EcmKey, Route, Arc<[u8]>);

impl GroupState {
    /// The newest ECM of the candidate in charge.
    fn current(&self) -> Option<Current> {
        let key = self.recent.back()?;
        self.latest
            .values()
            .find(|l| l.key == *key)
            .map(|l| (l.key, l.route, Arc::clone(&l.section)))
    }
}

#[derive(Debug)]
struct InputState {
    spec: CamInputSpec,
    stats: Arc<CamInputStats>,
    active: usize,
    fails: u32,
    benched: Vec<Option<Instant>>,
    skip_left: u32,
    groups: HashMap<u64, GroupState>,
    emm_recent: VecDeque<u64>,
    emm_window: (Option<Instant>, u32),
}

#[derive(Debug)]
struct Inflight {
    job: u64,
    cam: String,
    waiters: Vec<(u64, u64)>,
    attempts: u32,
    route: Route,
    section: Arc<[u8]>,
}

struct Task {
    opts: CamOptions,
    registry: Arc<Mutex<Registry>>,
    next: Arc<AtomicU64>,
    ctl_rx: mpsc::UnboundedReceiver<Ctl>,
    work_rx: mpsc::Receiver<Work>,
    reply_rx: mpsc::UnboundedReceiver<EcmReply>,
    reply_tx: mpsc::UnboundedSender<EcmReply>,
    inputs: HashMap<u64, InputState>,
    cache: CwCache,
    inflight: HashMap<EcmKey, Inflight>,
    jobs: HashMap<u64, EcmKey>,
    cancel: CancellationToken,
}

/// The identity of a key source: softcam id and ECM PID (FNV-1a; never zero by construction
/// of the PID marker bit).
fn source_id(cam: &str, pid: u16) -> u64 {
    let h = cam.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    (h ^ (u64::from(pid) << 48)).wrapping_mul(0x0100_0000_01b3) | 1
}

/// The key pair of an answer: even half first; an all-zero half is "not given".
fn key_pair(cw: &[u8; 16]) -> KeyPair {
    let half = |b: &[u8]| {
        let mut k = [0u8; 8];
        k.copy_from_slice(b);
        (k != [0; 8]).then(|| Key::new(k))
    };
    KeyPair {
        even: half(&cw[..8]),
        odd: half(&cw[8..]),
    }
}

/// Whether softcam `id` (for input `iid`) is connected and accepts `caid`; with `stable`, also
/// connected for at least `stable`.
fn usable(
    reg: &Registry,
    iid: u64,
    id: &str,
    caid: Option<u16>,
    now: Instant,
    stable: Option<Duration>,
) -> bool {
    let Some(cfg) = reg.configs.get(id).filter(|c| c.enabled) else {
        return false;
    };
    let client = if cfg.split_cam {
        reg.split.get(&(iid, id.to_owned()))
    } else {
        reg.shared.get(id)
    };
    let Some(status) = client.map(CamClient::status) else {
        // A split connection that does not exist yet is created when asked.
        return cfg.split_cam
            && stable.is_none()
            && caid.is_none_or(|c| cfg.caid.is_none_or(|x| x.0 == c));
    };
    let Some(up) = status.connected_for(now) else {
        return false;
    };
    if stable.is_some_and(|s| up < s) {
        return false;
    }
    let card_caid = cfg
        .caid
        .map(|c| c.0)
        .or(status.card.as_ref().map(|c| c.caid));
    caid.is_none_or(|c| card_caid == Some(c))
}

impl Task {
    async fn run(mut self) {
        let mut purge = tokio::time::interval(Duration::from_secs(10));
        let mut unstall = tokio::time::interval(STALL_RETRY);
        unstall.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                // Control messages first: an input registers (on the control channel) before
                // its first ECM (on the work channel), and an ECM handled before the
                // registration would be dropped; the stage sends an ECM only once, so that
                // cryptoperiod would go without key.
                biased;
                () = self.cancel.cancelled() => break,
                Some(c) = self.ctl_rx.recv() => self.on_ctl(c),
                Some(w) = self.work_rx.recv() => self.on_work(w),
                Some(r) = self.reply_rx.recv() => self.on_reply(r),
                _ = purge.tick() => self.cache.purge(Instant::now()),
                _ = unstall.tick() => self.unstall(Instant::now()),
            }
        }
        let mut reg = lock(&self.registry);
        reg.shared.clear();
        reg.split.clear();
    }

    fn spawn_client(&self, cfg: &Softcam, reg: &mut Registry) -> Option<CamClient> {
        match client_config(cfg, &self.opts) {
            Ok(c) => {
                reg.errors.remove(&cfg.id);
                let key = self.next.fetch_add(1, Ordering::Relaxed);
                Some(CamClient::spawn(key, c, self.reply_tx.clone()))
            }
            Err(e) => {
                tracing::error!(softcam = %cfg.id, "softcam not usable: {e}");
                reg.errors.insert(cfg.id.clone(), e);
                None
            }
        }
    }

    fn on_ctl(&mut self, c: Ctl) {
        match c {
            Ctl::Register(id, spec, stats) => {
                let n = spec.cams.len();
                self.inputs.insert(
                    id,
                    InputState {
                        skip_left: spec.skip_ecm,
                        spec,
                        stats,
                        active: 0,
                        fails: 0,
                        benched: vec![None; n],
                        groups: HashMap::new(),
                        emm_recent: VecDeque::new(),
                        emm_window: (None, 0),
                    },
                );
            }
            Ctl::Activate(id) => {
                if let Some(st) = self.inputs.get_mut(&id) {
                    st.skip_left = st.spec.skip_ecm;
                }
            }
            Ctl::Detach(id) => {
                self.inputs.remove(&id);
                lock(&self.registry).split.retain(|(i, _), _| *i != id);
                for f in self.inflight.values_mut() {
                    f.waiters.retain(|(i, _)| *i != id);
                }
            }
            Ctl::BadKey(id, slot) => self.bad_key(id, &slot),
            Ctl::Reconfigure(list) => self.reconfigure(list),
            Ctl::Reconnect(id) => {
                let reg = lock(&self.registry);
                if let Some(c) = reg.shared.get(&id) {
                    c.reconnect();
                }
                for ((_, cid), c) in &reg.split {
                    if *cid == id {
                        c.reconnect();
                    }
                }
            }
        }
    }

    fn reconfigure(&mut self, list: Vec<Softcam>) {
        let registry = Arc::clone(&self.registry);
        let mut reg = lock(&registry);
        let ids: Vec<String> = list.iter().map(|s| s.id.clone()).collect();
        reg.configs.retain(|id, _| ids.contains(id));
        reg.shared.retain(|id, _| ids.contains(id));
        reg.split.retain(|(_, id), _| ids.contains(id));
        reg.errors.retain(|id, _| ids.contains(id));
        for s in list {
            let changed = reg.configs.get(&s.id) != Some(&s);
            if changed {
                if reg.configs.contains_key(&s.id) {
                    tracing::info!(softcam = %s.id, "softcam changed: reconnecting");
                }
                reg.shared.remove(&s.id);
                reg.split.retain(|(_, id), _| *id != s.id);
                reg.errors.remove(&s.id);
            }
            if s.enabled && !s.split_cam && !reg.shared.contains_key(&s.id) {
                if let Some(c) = self.spawn_client(&s, &mut reg) {
                    reg.shared.insert(s.id.clone(), c);
                }
            } else if s.enabled && s.split_cam {
                // Validate the settings now, so a problem shows before the first ECM.
                if let Err(e) = client_config(&s, &self.opts) {
                    reg.errors.insert(s.id.clone(), e);
                }
            }
            reg.configs.insert(s.id.clone(), s);
        }
    }

    /// Picks the softcam for an ECM of `caid` for input `iid` (failover rules in the module
    /// docs) and hands it `job`. Returns the softcam id, or `None` when none can take it.
    fn send_job(&mut self, iid: u64, caid: u16, job: EcmJob, now: Instant) -> Option<String> {
        let registry = Arc::clone(&self.registry);
        let mut reg = lock(&registry);
        let st = self.inputs.get_mut(&iid)?;
        let n = st.spec.cams.len();
        let return_after = self.opts.return_after;
        let benched = |st: &InputState, i: usize| st.benched[i].is_some_and(|t| now < t);
        let mut choice = (0..n).find(|&i| {
            !benched(st, i)
                && usable(
                    &reg,
                    iid,
                    &st.spec.cams[i],
                    Some(caid),
                    now,
                    (i < st.active).then_some(return_after),
                )
        });
        if choice.is_none() {
            // Everything is benched: rather a softcam that failed than none.
            choice = (0..n).find(|&i| usable(&reg, iid, &st.spec.cams[i], Some(caid), now, None));
        }
        let i = choice?;
        if i != st.active {
            tracing::info!(
                stream = %st.spec.stream, input = %st.spec.input,
                from = %st.spec.cams[st.active], to = %st.spec.cams[i], "softcam switch"
            );
            st.active = i;
            st.fails = 0;
            inc(&st.stats.cam_switches);
        }
        let id = st.spec.cams[i].clone();
        if st.stats.active.load().as_deref().is_none_or(|a| **a != id) {
            st.stats.active.store(Some(Arc::new(id.clone())));
        }
        let split = reg.configs.get(&id).is_some_and(|c| c.split_cam);
        if split && !reg.split.contains_key(&(iid, id.clone())) {
            let cfg = reg.configs.get(&id).cloned()?;
            let c = self.spawn_client(&cfg, &mut reg)?;
            reg.split.insert((iid, id.clone()), c);
        }
        let client = if split {
            reg.split.get(&(iid, id.clone()))
        } else {
            reg.shared.get(&id)
        }?;
        client.ecm(job).then_some(id)
    }

    /// Asks for `key` on behalf of `waiter` (input, group).
    #[allow(clippy::too_many_arguments)]
    fn request(
        &mut self,
        waiter: (u64, u64),
        key: EcmKey,
        route: Route,
        section: Arc<[u8]>,
        attempts: u32,
        use_cache: bool,
        now: Instant,
    ) {
        let Some(st) = self.inputs.get(&waiter.0) else {
            return;
        };
        let stats = Arc::clone(&st.stats);
        if use_cache && let Some(cw) = self.cache.get(&key, now) {
            inc(&stats.cache_hits);
            let cam = st.spec.cams.get(st.active).cloned();
            self.apply(waiter, key, &cw, None, cam.as_deref());
            return;
        }
        if let Some(f) = self.inflight.get_mut(&key) {
            if !f.waiters.contains(&waiter) {
                f.waiters.push(waiter);
                inc(&stats.joined);
            }
            return;
        }
        let job = self.next.fetch_add(1, Ordering::Relaxed);
        let ej = EcmJob {
            id: job,
            tag: waiter.1,
            route,
            section: section.to_vec(),
        };
        let Some(cam) = self.send_job(waiter.0, route.caid, ej, now) else {
            inc(&stats.no_cam);
            self.stall(waiter, true);
            return;
        };
        self.stall(waiter, false);
        inc(&stats.requests);
        self.jobs.insert(job, key);
        self.inflight.insert(
            key,
            Inflight {
                job,
                cam,
                waiters: vec![waiter],
                attempts,
                route,
                section,
            },
        );
    }

    fn stall(&mut self, (iid, gid): (u64, u64), stalled: bool) {
        if let Some(gs) = self
            .inputs
            .get_mut(&iid)
            .and_then(|st| st.groups.get_mut(&gid))
        {
            gs.stalled = stalled;
        }
    }

    /// Asks again for the current ECM of every stalled group (a softcam may have connected).
    fn unstall(&mut self, now: Instant) {
        let todo: Vec<((u64, u64), Current)> = self
            .inputs
            .iter()
            .flat_map(|(iid, st)| {
                st.groups
                    .iter()
                    .filter(|(_, g)| g.stalled)
                    .filter_map(move |(gid, g)| g.current().map(|c| ((*iid, *gid), c)))
            })
            .collect();
        for (w, (key, route, section)) in todo {
            if !self.inflight.contains_key(&key) {
                self.request(w, key, route, section, 1, true, now);
            }
        }
    }

    /// Writes an answer into a waiter's slot, unless the waiter has moved on to newer ECMs.
    /// The keys carry the identity of their source (softcam `cam` and ECM PID), so the stage
    /// can trust a changed half from a source that already proved itself (lead decision 6).
    fn apply(
        &mut self,
        (iid, gid): (u64, u64),
        key: EcmKey,
        cw: &[u8; 16],
        ms: Option<u64>,
        cam: Option<&str>,
    ) {
        let Some(st) = self.inputs.get_mut(&iid) else {
            return;
        };
        inc(&st.stats.ok);
        if let Some(ms) = ms {
            st.stats.last_ms.store(ms + 1, Ordering::Relaxed);
        }
        let Some(gs) = st.groups.get_mut(&gid) else {
            return;
        };
        if !gs.recent.contains(&key) {
            return;
        }
        let pid = gs
            .latest
            .iter()
            .find(|(_, l)| l.key == key)
            .map(|(p, _)| *p);
        if let Some(pid) = pid {
            st.stats.ecm.store(
                (u64::from(key.caid) << 16) | u64::from(pid) | (1 << 32),
                Ordering::Relaxed,
            );
        }
        match (cam, pid) {
            (Some(cam), Some(pid)) => gs.group.slot.set_from(key_pair(cw), source_id(cam, pid)),
            _ => gs.group.slot.set(key_pair(cw)),
        }
        gs.applied = Some(key);
        gs.stalled = false;
    }

    /// The candidates of a group that a connected softcam of the input accepts (all of them
    /// when none fits, so something is tried once a softcam connects).
    fn fitting(&self, iid: u64, group: &Group, now: Instant) -> Vec<Candidate> {
        let Some(st) = self.inputs.get(&iid) else {
            return Vec::new();
        };
        let reg = lock(&self.registry);
        let fit: Vec<Candidate> = group
            .candidates
            .iter()
            .filter(|c| {
                st.spec
                    .cams
                    .iter()
                    .any(|id| usable(&reg, iid, id, Some(c.caid), now, None))
            })
            .cloned()
            .collect();
        if fit.is_empty() {
            group.candidates.clone()
        } else {
            fit
        }
    }

    fn on_work(&mut self, w: Work) {
        let now = Instant::now();
        match w {
            Work::Ecm {
                input,
                group,
                pid,
                route,
                section,
            } => {
                let split = self.inputs.get(&input).is_some_and(|st| {
                    let reg = lock(&self.registry);
                    st.spec
                        .cams
                        .iter()
                        .any(|id| reg.configs.get(id).is_some_and(|c| c.split_cam))
                });
                let key = EcmKey::of(route.caid, &section);
                let key = if split { key.scoped(input) } else { key };
                let fitting = self.fitting(input, &group, now);
                let Some(st) = self.inputs.get_mut(&input) else {
                    return;
                };
                let gid = group.id;
                let gs = st.groups.entry(gid).or_insert_with(|| GroupState {
                    group: Arc::clone(&group),
                    rank: 0,
                    latest: HashMap::new(),
                    recent: VecDeque::new(),
                    applied: None,
                    stalled: false,
                });
                gs.group = group;
                let section: Arc<[u8]> = Arc::from(section);
                gs.latest.insert(
                    pid,
                    Latest {
                        key,
                        route,
                        section: Arc::clone(&section),
                    },
                );
                let target = &fitting[gs.rank % fitting.len().max(1)];
                if target.pid != pid {
                    return;
                }
                if gs.recent.len() >= 4 {
                    gs.recent.pop_front();
                }
                gs.recent.push_back(key);
                if st.skip_left > 0 {
                    st.skip_left -= 1;
                    inc(&st.stats.skipped);
                    return;
                }
                self.request((input, gid), key, route, section, 1, true, now);
            }
            Work::Emm {
                input,
                caid,
                section,
            } => self.emm(input, caid, &section, now),
        }
    }

    fn emm(&mut self, iid: u64, caid: u16, section: &[u8], now: Instant) {
        let Some(st) = self.inputs.get_mut(&iid) else {
            return;
        };
        let h = EcmKey::of(caid, section).hash;
        if st.emm_recent.contains(&h) {
            return;
        }
        if st.emm_recent.len() >= 64 {
            st.emm_recent.pop_front();
        }
        st.emm_recent.push_back(h);
        let (start, count) = &mut st.emm_window;
        if start.is_none_or(|s| now.saturating_duration_since(s) >= Duration::from_secs(1)) {
            *start = Some(now);
            *count = 0;
        }
        if *count >= self.opts.emm_per_second {
            return;
        }
        let Some(id) = st.spec.cams.get(st.active) else {
            return;
        };
        let reg = lock(&self.registry);
        let Some(cfg) = reg.configs.get(id).filter(|c| c.enabled && c.emm) else {
            return;
        };
        let client = if cfg.split_cam {
            reg.split.get(&(iid, id.clone()))
        } else {
            reg.shared.get(id)
        };
        let Some(client) = client else {
            return;
        };
        let status = client.status();
        let Some(card) = status.card.as_ref().filter(|c| c.au) else {
            return;
        };
        if cfg.caid.map_or(card.caid, |c| c.0) != caid || status.state != CamState::Connected {
            return;
        }
        let route = Route {
            sid: 0,
            caid,
            provider: 0,
        };
        if client.emm(route, section.to_vec()) {
            *count += 1;
            inc(&st.stats.emm_sent);
        }
    }

    /// Counts a failure of softcam `cam` for input `iid`; three in a row bench it.
    fn fail(&mut self, iid: u64, cam: &str, now: Instant) {
        let Some(st) = self.inputs.get_mut(&iid) else {
            return;
        };
        if st.spec.cams.get(st.active).map(String::as_str) != Some(cam) {
            return;
        }
        st.fails += 1;
        if st.fails >= self.opts.fails_to_switch.max(1) {
            tracing::warn!(
                stream = %st.spec.stream, input = %st.spec.input, softcam = %cam,
                "softcam failed {} times in a row", st.fails
            );
            st.benched[st.active] = Some(now + self.opts.return_after);
            st.fails = 0;
        }
    }

    fn on_reply(&mut self, r: EcmReply) {
        let now = Instant::now();
        let Some(key) = self.jobs.remove(&r.id) else {
            return;
        };
        let Some(f) = self.inflight.remove(&key) else {
            return;
        };
        if f.job != r.id {
            return;
        }
        let ms = u64::try_from(r.elapsed.as_millis()).unwrap_or(u64::MAX - 1);
        match r.outcome {
            EcmOutcome::Cw(cw) => {
                self.cache.insert(key, cw, now);
                for w in f.waiters {
                    if let Some(st) = self.inputs.get_mut(&w.0)
                        && st.spec.cams.get(st.active) == Some(&f.cam)
                    {
                        st.fails = 0;
                    }
                    self.apply(w, key, &cw, Some(ms), Some(&f.cam));
                }
            }
            EcmOutcome::Superseded => {}
            outcome => {
                for &w in &f.waiters {
                    if let Some(st) = self.inputs.get(&w.0) {
                        inc(match outcome {
                            EcmOutcome::Empty => &st.stats.empty,
                            EcmOutcome::Timeout => &st.stats.timeouts,
                            _ => &st.stats.failed,
                        });
                    }
                    self.fail(w.0, &f.cam, now);
                }
                self.retry(f, key, outcome == EcmOutcome::Empty, now);
            }
        }
    }

    /// After a failed request: on an empty answer the next candidate of the group (if there
    /// is one), otherwise the same ECM again on the softcam now in charge.
    fn retry(&mut self, f: Inflight, key: EcmKey, empty: bool, now: Instant) {
        let max = (self.opts.fails_to_switch.max(1) * 3).min(12);
        for (iid, gid) in f.waiters {
            let Some(group) = self
                .inputs
                .get(&iid)
                .and_then(|st| st.groups.get(&gid))
                .map(|gs| Arc::clone(&gs.group))
            else {
                continue;
            };
            let fitting = self.fitting(iid, &group, now);
            let Some(gs) = self
                .inputs
                .get_mut(&iid)
                .and_then(|st| st.groups.get_mut(&gid))
            else {
                continue;
            };
            let current = gs.recent.back() == Some(&key);
            if !current {
                continue;
            }
            if empty && fitting.len() > 1 {
                gs.rank += 1;
                let next = &fitting[gs.rank % fitting.len()];
                if let Some(l) = gs.latest.get(&next.pid) {
                    let (k, route, section) = (l.key, l.route, Arc::clone(&l.section));
                    gs.recent.push_back(k);
                    if gs.recent.len() > 4 {
                        gs.recent.pop_front();
                    }
                    self.request((iid, gid), k, route, section, 1, true, now);
                }
                continue;
            }
            if f.attempts >= max {
                gs.stalled = true;
            } else {
                self.request(
                    (iid, gid),
                    key,
                    f.route,
                    Arc::clone(&f.section),
                    f.attempts + 1,
                    false,
                    now,
                );
            }
        }
    }

    fn bad_key(&mut self, iid: u64, slot: &KeySlot) {
        let now = Instant::now();
        let Some(st) = self.inputs.get_mut(&iid) else {
            return;
        };
        let Some((gid, gs)) = st.groups.iter_mut().find(|(_, g)| g.group.slot.same(slot)) else {
            return;
        };
        let gid = *gid;
        let Some(applied) = gs.applied.take() else {
            return;
        };
        self.cache.remove(&applied);
        let latest = gs
            .latest
            .values()
            .find(|l| gs.recent.back() == Some(&l.key))
            .map(|l| (l.key, l.route, Arc::clone(&l.section)));
        let cam = st.spec.cams.get(st.active).cloned();
        tracing::warn!(
            stream = %st.spec.stream, input = %st.spec.input, ecm = %applied.short(),
            "control words do not descramble the stream: asking again"
        );
        if let Some(cam) = cam {
            self.fail(iid, &cam, now);
        }
        if let Some((key, route, section)) = latest {
            self.request((iid, gid), key, route, section, 1, false, now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_pair_skips_zero_halves() {
        let mut cw = [0u8; 16];
        cw[8..].fill(7);
        let p = key_pair(&cw);
        assert!(p.even.is_none());
        assert_eq!(p.odd, Some(Key::new([7; 8])));
    }

    #[test]
    fn provider_ident_from_private_data() {
        assert_eq!(provider_of(&[]), 0);
        assert_eq!(provider_of(&[1, 2]), 0x102);
        assert_eq!(provider_of(&[1, 2, 3]), 0x10203);
        assert_eq!(provider_of(&[1, 2, 3, 4]), 0);
    }
}
