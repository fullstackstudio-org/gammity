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
//! - **ECM channels**: the candidates of a slot are its ECM streams whose CAID one of the
//!   connected softcams accepts (its `caid`, else the CAID of its card). A channel is one ECM
//!   PID, or for Irdeto one ChID on a PID (several often share a PID, and a card is subscribed
//!   to some of them only).
//! - **Requests** (the card is shared and its time is precious): an ECM is asked when its
//!   content is new to its channel; one already answered (with or without control words), in
//!   flight or waiting is never sent again while it is current. Exceptions: a timed-out ECM is
//!   asked again after the wait, for `retry_for` (30 s) after its content last changed; the
//!   channel in charge gets one retry after a passing empty answer. An ECM that never went out
//!   (no softcam, connection lost, queue full) stays due while the input is on air. A newer ECM
//!   of a channel replaces a queued older one.
//! - **Channel choice**: while a channel delivers control words, its new ECMs are asked first.
//!   The other channels are probed one at a time when they need it (new, or their wait is
//!   over; those that delivered before first, then in PMT order), and only channels whose CAID
//!   a connected softcam accepts. A channel that fails while another may deliver is demoted:
//!   `demote_for` (60 s), doubling for a channel that never delivered up to ten times that; a
//!   second channel that delivers is parked the same way. Otherwise a channel backs off 1 s,
//!   2 s, 4 s .. 10 s. Demotions are lifted (and their growth reset) when the channel in charge
//!   answers empty; a channel in charge whose ECMs stop changing for `demote_for` no longer
//!   blocks the others.
//! - **Shared empty answers**: an ECM a softcam answered empty is not asked of it again for
//!   `demote_for`, also not for another input.
//! - **`skip_ecm`**: the first N ECMs after the input goes on air are not sent.
//! - **[`CwCache`]**: answers per (CAID, ECM hash) for 60 s; a request that is already in
//!   flight is not sent again: whoever asks joins it. Two streams with the same service make
//!   one request per ECM.
//! - **Failover** over the input's `cams[]` (the first is the primary softcam, the others are
//!   backups): requests go to the first connected softcam whose CAID fits; a softcam that
//!   fails three times in a row (time-outs or empty answers; `failover_after`, counted per
//!   softcam) is left out for 30 s (`return_after_s`), and on a lost connection or such a
//!   failure the next one takes over; an earlier one is used again once it has been connected
//!   for `return_after_s` and is not left out. Empty answers count only while no channel of
//!   the slot can deliver. What the channels learned is kept per softcam over a switch (a
//!   softcam seen for the first time starts fresh). A switch to a later softcam because the
//!   one in charge failed raises the event `softcam_failover`, a switch back to a softcam the
//!   input failed over from (or to the primary) `softcam_recovered` (on the stream event bus,
//!   so the stream's event log, alerts and webhooks get them); a switch only because an ECM
//!   has another CAID raises nothing. The input shows since when it is away from its primary
//!   and why ([`CamFailover`]).
//! - **Parallel mode** (`mode: parallel`): a new ECM is asked of the first two connected
//!   softcams at once (the pair is chosen by the failover rules above; a softcam that answered
//!   that ECM empty moments ago is left out, so the other goes alone) and the first valid
//!   control word wins; the answer of the other one only feeds its health (time-outs and lost
//!   connections count against it whichever leg it is, so a failing partner drops out of the
//!   pair; they count as `leg_timeouts`, not as failed requests). Without control words the
//!   request gets one verdict when its last leg is done: an empty answer of either leg makes
//!   the channel wait as after any empty answer. The scheduler is the same: one request per
//!   content and channel, the same backoff, demotion and urgent-first queue, and each
//!   connection keeps its own `max_ecm_per_s` cap, so the pair costs the cap of two
//!   connections, never more. Both requests count in `requests`; a full queue on one
//!   connection just means the other answer is the only one. The keys of the pair count as
//!   one source for the stage (both softcams read the same card).
//! - **Off air**: an input that left the air (`on_deactivate`) asks nothing, also no retries;
//!   key slots that leave the routing are forgotten; requests whose connection is gone are
//!   given up.
//! - **Cap**: each connection sends at most `max_ecm_per_s` requests per second
//!   ([`CamClient`]); urgent requests (new ECMs of the channel in charge) go first, and a
//!   full queue answers `Busy` (counted as `busy`; the tick asks again).
//! - **Logs**: one warning when a slot loses its control words (with the kind of answer:
//!   newcamd carries no reason text), a summary every `summary_every` while it lasts, and one
//!   line when they are back; single requests log at debug level only.
//! - **EMM** (softcam `emm: true`): EMMs of the card's CAID, deduplicated and limited to 20 per
//!   second per input, only to the softcam the input descrambles with now, and only when the
//!   card accepts updates.
//! - A wrong key (the stage reports it) drops the cached answer and asks again.
//! - An ECM that could not be asked (no softcam connected, or the connection was lost) is
//!   asked again on the next tick (250 ms; nothing reaches a card meanwhile), so a softcam
//!   that (re)connects serves the running cryptoperiod instead of waiting for the next ECM.
//!
//! Inputs that are not on air send nothing: the stage only taps the input on air (CAS-AD-7).
//! Control words, ECM and EMM content never appear in logs (CAS-AD-10).

pub mod cache;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use arc_swap::ArcSwapOption;
use gammity_config::model::{CamMode, Softcam};
use gammity_core::stream::stages::{EcmStream, EmmStream, ProgramPlan};
use gammity_core::{StreamEvent, StreamEventKind, StreamEvents, StreamId};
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
    /// How long a failing ECM channel is left alone while another may deliver (also: after
    /// how long without new ECMs the channel in charge no longer blocks the others).
    pub demote_for: Duration,
    /// First wait after a failed answer when no other channel can help; it doubles.
    pub backoff_first: Duration,
    /// Longest such wait (about a crypto period).
    pub backoff_max: Duration,
    /// An ECM that did not change for this long is not asked again (an input that stopped
    /// sending it, a CA PID that left the PMT).
    pub retry_for: Duration,
    /// How often a slot that stays without control words is logged again.
    pub summary_every: Duration,
    /// Where the events `softcam_failover` and `softcam_recovered` go (the stream event bus
    /// of the process); `None` publishes nothing.
    pub events: Option<StreamEvents>,
}

impl Default for CamOptions {
    fn default() -> Self {
        Self {
            return_after: Duration::from_secs(30),
            fails_to_switch: 3,
            cache_ttl: cache::CACHE_TTL,
            keepalive: Duration::from_secs(30),
            emm_per_second: 20,
            demote_for: Duration::from_secs(60),
            backoff_first: Duration::from_secs(1),
            backoff_max: Duration::from_secs(10),
            retry_for: Duration::from_secs(30),
            summary_every: Duration::from_secs(300),
            events: None,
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
    /// `failover` (ask one softcam) or `parallel` (ask the first two connected ones).
    pub mode: CamMode,
    /// Failures in a row after which the next softcam takes over (`None`: the service
    /// default, 3).
    pub fails_to_switch: Option<u32>,
    /// How long an earlier softcam must be connected and healthy before it takes over again
    /// (`None`: the service default, 30 s).
    pub return_after: Option<Duration>,
}

impl CamInputSpec {
    /// An input with the default failover rules (`failover` mode, no overrides).
    #[must_use]
    pub fn new(stream: &str, input: &str, cams: Vec<String>) -> Self {
        Self {
            stream: stream.to_owned(),
            input: input.to_owned(),
            cams,
            skip_ecm: 0,
            emm: false,
            mode: CamMode::Failover,
            fails_to_switch: None,
            return_after: None,
        }
    }
}

/// Why an input has no control words. newcamd answers carry no reason text, so this is the
/// kind of answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EcmFailure {
    /// The softcam answered without control words (OSCam: not found, an unsubscribed channel,
    /// a rejected group, no matching reader).
    NotFound,
    /// No answer within `ecm_timeout_ms`.
    Timeout,
    /// The connection went down before the answer.
    ConnectionLost,
    /// The ECM could not be sent (too long or malformed).
    Rejected,
    /// No connected softcam accepts the CAID.
    NoSoftcam,
}

impl EcmFailure {
    fn code(self) -> u8 {
        match self {
            Self::NotFound => 1,
            Self::Timeout => 2,
            Self::ConnectionLost => 3,
            Self::Rejected => 4,
            Self::NoSoftcam => 5,
        }
    }

    /// What a softcam did, for a sentence about it ("oscam-a gave no answer").
    #[must_use]
    pub fn phrase(self) -> &'static str {
        match self {
            Self::NotFound => "answered without control words",
            Self::Timeout => "gave no answer",
            Self::ConnectionLost => "lost its connection",
            Self::Rejected => "refused the ECM",
            Self::NoSoftcam => "is not connected",
        }
    }

    fn from_code(c: u8) -> Option<Self> {
        Some(match c {
            1 => Self::NotFound,
            2 => Self::Timeout,
            3 => Self::ConnectionLost,
            4 => Self::Rejected,
            5 => Self::NoSoftcam,
            _ => return None,
        })
    }
}

impl fmt::Display for EcmFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotFound => "not found (empty answer)",
            Self::Timeout => "timeout",
            Self::ConnectionLost => "connection lost",
            Self::Rejected => "ECM rejected",
            Self::NoSoftcam => "no softcam connected",
        })
    }
}

/// Counters of one input's softcam use.
#[derive(Debug, Default)]
pub struct CamInputStats {
    requests: AtomicU64,
    deduped: AtomicU64,
    suppressed: AtomicU64,
    failure: AtomicU8,
    ok: AtomicU64,
    empty: AtomicU64,
    timeouts: AtomicU64,
    leg_timeouts: AtomicU64,
    failed: AtomicU64,
    cache_hits: AtomicU64,
    joined: AtomicU64,
    skipped: AtomicU64,
    no_cam: AtomicU64,
    dropped: AtomicU64,
    busy: AtomicU64,
    emm_sent: AtomicU64,
    cam_switches: AtomicU64,
    last_ms: AtomicU64,
    /// ECM in charge: bit 32 set when known, CAID in bits 16..32, PID in bits 0..16.
    ecm: AtomicU64,
    active: ArcSwapOption<String>,
    /// The input asks two softcams at once (`mode: parallel`).
    parallel: AtomicBool,
    /// Set while the input is served by a backup softcam.
    failover: Mutex<Option<CamFailover>>,
}

/// Why and since when an input is served by a backup softcam instead of its primary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CamFailover {
    /// When the input left its primary softcam, Unix milliseconds.
    pub since_ms: u64,
    /// The primary softcam (the first of `cams`).
    pub primary: String,
    /// Why the primary is not in charge (the kind of answer; newcamd carries no reason text).
    pub reason: EcmFailure,
}

/// A copy of [`CamInputStats`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct CamInputSnapshot {
    /// Requests sent to a softcam (retries included).
    pub requests: u64,
    /// ECMs not sent because the same ECM was answered, in flight or waiting already.
    pub deduped: u64,
    /// ECMs not sent (yet) because their channel waits (backoff or demotion) or another
    /// channel delivers.
    pub suppressed: u64,
    /// Why the input has no control words now (`None` while they arrive).
    pub failure: Option<EcmFailure>,
    /// Answers with control words (cache hits included).
    pub ok: u64,
    /// Empty answers.
    pub empty: u64,
    /// Requests that timed out (in `parallel` mode: neither softcam answered).
    pub timeouts: u64,
    /// `parallel` mode: time-outs of one softcam of a pair whose request the other one
    /// answered (they count against that softcam, not as a failed request).
    pub leg_timeouts: u64,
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
    /// Requests a full softcam connection queue did not take (asked again on the tick).
    pub busy: u64,
    /// EMMs forwarded.
    pub emm_sent: u64,
    /// Changes of the softcam in charge.
    pub cam_switches: u64,
    /// Response time of the last answer, in ms.
    pub last_ms: Option<u64>,
    /// The softcam in charge.
    pub active_cam: Option<String>,
    /// The input asks two softcams at once (`mode: parallel`).
    pub parallel: bool,
    /// Set while a backup softcam is in charge: since when and why the primary is not.
    pub failover: Option<CamFailover>,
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
            deduped: get(&self.deduped),
            suppressed: get(&self.suppressed),
            failure: EcmFailure::from_code(self.failure.load(Ordering::Relaxed)),
            ok: get(&self.ok),
            empty: get(&self.empty),
            timeouts: get(&self.timeouts),
            leg_timeouts: get(&self.leg_timeouts),
            failed: get(&self.failed),
            cache_hits: get(&self.cache_hits),
            joined: get(&self.joined),
            skipped: get(&self.skipped),
            no_cam: get(&self.no_cam),
            dropped: get(&self.dropped),
            busy: get(&self.busy),
            emm_sent: get(&self.emm_sent),
            cam_switches: get(&self.cam_switches),
            last_ms: (last > 0).then(|| last - 1),
            active_cam: self.active.load_full().map(|s| (*s).clone()),
            parallel: self.parallel.load(Ordering::Relaxed),
            failover: lock(&self.failover).clone(),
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
    /// ECMs not sent because the same ECM was answered, in flight or waiting already (inputs
    /// with this softcam in charge).
    pub ecm_deduped: u64,
    /// ECMs not sent (yet) because their channel waited or another channel delivered.
    pub ecm_suppressed: u64,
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
    Deactivate(u64),
    /// The key slots (group ids) the input's routing has now; the others are dropped.
    Groups(u64, Vec<u64>),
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

/// Most ECM channels tracked per key slot.
const MAX_CHANNELS: usize = 16;

/// How often waiting ECMs are looked at (backoff over, a softcam connected).
const TICK: Duration = Duration::from_millis(250);

/// A request still unanswered after this long is given up as lost (a safety net: the client
/// answers every job, also when it is dropped).
const INFLIGHT_MAX: Duration = Duration::from_secs(60);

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
        let _ = self
            .ctl
            .send(Ctl::Groups(self.id, groups.iter().map(|g| g.id).collect()));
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

    fn on_deactivate(&self) {
        let _ = self.ctl.send(Ctl::Deactivate(self.id));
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
    sched: HashMap<String, SchedCount>,
}

/// ECMs not sent, per softcam.
#[derive(Debug, Default, Clone, Copy)]
struct SchedCount {
    deduped: u64,
    suppressed: u64,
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
        max_ecm_per_s: s.max_ecm_per_s.max(1),
    })
}

/// What [`test_login`] found.
#[derive(Debug, Clone)]
pub struct LoginTest {
    /// How the connection ended up: `Connected`, `LoginFailed`, `Down`, or `Connecting` when
    /// the server did not answer in time.
    pub state: CamState,
    /// The card the server reported, after a good login.
    pub card: Option<Arc<newcamd::CardData>>,
    /// From the start of the attempt to its end.
    pub elapsed: Duration,
    /// Why it failed (never contains the password or the DES key).
    pub error: Option<String>,
}

/// Logs in to the candidate `softcam` once and drops the connection again: no ECM, no EMM and
/// no retry is sent, so the card is not touched. Nothing is stored in a service. `enabled` is
/// ignored.
///
/// # Errors
///
/// A message for people when the entry cannot be used at all (an unresolvable password or
/// DES key).
pub async fn test_login(softcam: &Softcam) -> Result<LoginTest, String> {
    let mut cfg = client_config(softcam, &CamOptions::default())?;
    // One attempt only: a failed login must not be retried while we wait.
    cfg.reconnect_delay = Duration::from_secs(3600);
    let limit = cfg.connect_timeout + Duration::from_secs(1);
    let started = tokio::time::Instant::now();
    let (replies, _unused) = mpsc::unbounded_channel();
    let client = CamClient::spawn(0, cfg, replies);
    let mut watch = client.watch();
    let done = |s: &newcamd::CamStatus| s.state != CamState::Connecting;
    let waited = tokio::time::timeout(limit, async {
        loop {
            if done(&watch.borrow_and_update()) {
                return;
            }
            if watch.changed().await.is_err() {
                return;
            }
        }
    })
    .await;
    let status = client.status();
    let state = if waited.is_err() {
        CamState::Connecting
    } else {
        status.state
    };
    let error = match state {
        CamState::Connected => None,
        CamState::Connecting => Some("no answer from the server in time".to_owned()),
        CamState::LoginFailed => Some(
            status
                .last_error
                .unwrap_or_else(|| "login refused by the server".to_owned()),
        ),
        CamState::Down => Some(
            status
                .last_error
                .unwrap_or_else(|| "cannot connect".to_owned()),
        ),
    };
    Ok(LoginTest {
        state,
        card: status.card,
        elapsed: started.elapsed(),
        error,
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
            negative: HashMap::new(),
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
        stats
            .parallel
            .store(spec.mode == CamMode::Parallel, Ordering::Relaxed);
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
                    stats.ecm_capped += s.ecm_capped;
                    stats.emm_sent += s.emm_sent;
                    stats.last_ms = stats.last_ms.or(s.last_ms);
                    stats.avg_ms = stats.avg_ms.or(s.avg_ms);
                    stats.p95_ms = stats.p95_ms.max(s.p95_ms);
                }
                let card = first.as_ref().and_then(|s| s.card.clone());
                let sched = reg.sched.get(id).copied().unwrap_or_default();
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
                    ecm_deduped: sched.deduped,
                    ecm_suppressed: sched.suppressed,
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

#[derive(Debug, Clone)]
struct Latest {
    key: EcmKey,
    route: Route,
    section: Arc<[u8]>,
}

/// One ECM channel of a key slot: an ECM PID and, for CA systems that carry several channels
/// on one PID, the channel id within it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ChanId {
    pid: u16,
    sub: u16,
}

/// The channel id of an ECM within its PID: the ChID of Irdeto (bytes 6..8 of the section,
/// where OSCam's `get_subid` reads it too); 0 for every other CA system. Several Irdeto
/// channels often share one ECM PID, and a card is subscribed to some of them only.
///
/// OSCam also reads a sub id for Seca (bytes 7..9), Viaccess (8..10), Videoguard (11..13) and
/// DRE-Crypt (6..8). Those offsets are not verified here, so those systems are tracked per
/// PID: a PID with several channels of them then counts as one channel (its sections keep
/// changing, so each is asked once, and a failing PID is demoted or backs off as a whole).
fn sub_channel(caid: u16, section: &[u8]) -> u16 {
    match (caid >> 8, section.get(6..8)) {
        (0x06, Some(&[a, b])) => u16::from_be_bytes([a, b]),
        _ => 0,
    }
}

/// Request state of one ECM channel.
#[derive(Debug)]
struct Channel {
    /// PMT position of the PID, then order of discovery.
    order: (usize, u64),
    /// The newest ECM.
    latest: Latest,
    /// When the content of the channel last changed.
    changed: Instant,
    /// The last few ECMs of the channel (an answer to an older one is stale).
    recent: VecDeque<EcmKey>,
    /// The ECM of this channel in flight.
    in_flight: Option<EcmKey>,
    /// What the channel learned with the softcam in charge.
    hist: History,
    /// No softcam could take the request (nothing went out); asked again on the tick.
    stalled: bool,
}

/// What a channel learned about one softcam: kept per softcam over a switch, so two softcams
/// that both lack a channel do not make each other ask it again and again.
#[derive(Debug, Clone, Copy, Default)]
struct History {
    /// The newest ECM that is never sent again while it is current: answered (with or without
    /// control words), or skipped by `skip_ecm`.
    done: Option<EcmKey>,
    /// The ECM that got its one retry after an empty answer (a channel that delivered lately).
    retried: Option<EcmKey>,
    /// The ECM whose last request timed out (retried only for `retry_for`).
    timed_out: Option<EcmKey>,
    /// Demotions in a row of a channel that never delivered (each one lasts twice as long).
    demotions: u32,
    /// Failed answers in a row.
    fails: u32,
    /// No request before this time (backoff or demotion).
    not_before: Option<Instant>,
    /// The wait is a demotion: another channel may deliver; lifted when the preferred
    /// channel fails.
    demoted: bool,
    /// The last answer with control words.
    last_found: Option<Instant>,
}

impl Channel {
    fn new(order: (usize, u64), latest: Latest, now: Instant) -> Self {
        let mut recent = VecDeque::with_capacity(4);
        recent.push_back(latest.key);
        Self {
            order,
            latest,
            changed: now,
            recent,
            in_flight: None,
            hist: History::default(),
            stalled: false,
        }
    }

    fn update(&mut self, latest: Latest, now: Instant) {
        if self.recent.len() >= 4 {
            self.recent.pop_front();
        }
        self.recent.push_back(latest.key);
        self.latest = latest;
        self.changed = now;
    }

    fn waiting(&self, now: Instant) -> bool {
        self.hist.not_before.is_some_and(|t| now < t)
    }

    /// The newest ECM is not answered, not in flight, and the channel does not wait. A
    /// timed-out ECM is asked again only within `retry_for` of its last change; one that never
    /// got an answer (no softcam, connection lost, queue full) stays due.
    fn needs_request(&self, now: Instant, retry_for: Duration) -> bool {
        let k = self.latest.key;
        self.in_flight != Some(k)
            && self.hist.done != Some(k)
            && !self.waiting(now)
            && (self.hist.timed_out != Some(k)
                || now.saturating_duration_since(self.changed) < retry_for)
    }

    /// A channel nobody asked yet that may be asked now (it may still deliver).
    fn untried(&self, now: Instant) -> bool {
        self.hist.fails == 0
            && self.hist.last_found.is_none()
            && !self.stalled
            && !self.waiting(now)
    }
}

/// What a group learned with a softcam not in charge: its preferred channel and the channel
/// histories.
type Saved = (Option<ChanId>, Vec<(ChanId, History)>);

/// A key slot without control words: since when, why, and when it was last logged.
#[derive(Debug)]
struct Outage {
    since: Instant,
    reason: EcmFailure,
    logged: Instant,
    failures: u64,
}

#[derive(Debug)]
struct GroupState {
    group: Arc<Group>,
    channels: HashMap<ChanId, Channel>,
    /// The channel that delivers control words; only it is asked while it does.
    preferred: Option<ChanId>,
    /// The ECM whose answer is in the slot.
    applied: Option<(ChanId, EcmKey)>,
    /// Channels discovered so far (for their order).
    seen: u64,
    outage: Option<Outage>,
    /// Channel histories and the preferred channel of softcams that are not in charge.
    saved: HashMap<String, Saved>,
}

impl GroupState {
    fn new(group: Arc<Group>) -> Self {
        Self {
            group,
            channels: HashMap::new(),
            preferred: None,
            applied: None,
            seen: 0,
            outage: None,
            saved: HashMap::new(),
        }
    }

    /// Takes a new plan of the group: channels whose PID left the PMT go.
    fn set_group(&mut self, group: Arc<Group>) {
        self.channels
            .retain(|id, _| group.candidates.iter().any(|c| c.pid == id.pid));
        for (id, ch) in &mut self.channels {
            ch.order.0 = group
                .candidates
                .iter()
                .position(|c| c.pid == id.pid)
                .unwrap_or(usize::MAX);
        }
        if self
            .preferred
            .is_some_and(|p| !self.channels.contains_key(&p))
        {
            self.preferred = None;
        }
        self.group = group;
    }

    /// Another softcam takes over: keep what was learned with `from`, and take what was
    /// learned with `to` before (a fresh start for channels it never saw).
    fn switch_cam(&mut self, from: &str, to: &str) {
        let mine: Vec<(ChanId, History)> =
            self.channels.iter().map(|(id, c)| (*id, c.hist)).collect();
        self.saved.insert(from.to_owned(), (self.preferred, mine));
        let (preferred, theirs) = self.saved.remove(to).unwrap_or_default();
        for (id, ch) in &mut self.channels {
            ch.hist = theirs
                .iter()
                .find(|(i, _)| i == id)
                .map(|(_, h)| *h)
                .unwrap_or_default();
            ch.stalled = false;
        }
        self.preferred = preferred.filter(|p| self.channels.contains_key(p));
    }

    /// Whether the preferred channel delivers and its ECMs keep changing.
    fn fresh_preferred(&self, fit: &[u16], now: Instant, stale_after: Duration) -> Option<ChanId> {
        let p = self.preferred?;
        let c = self.channels.get(&p)?;
        (fit.contains(&p.pid)
            && c.hist.fails == 0
            && now.saturating_duration_since(c.changed) < stale_after)
            .then_some(p)
    }

    /// The channel to ask now (`fit`: the PIDs whose CAID a softcam of the input accepts):
    /// the preferred channel when its newest ECM needs a request; otherwise one probe at a
    /// time among the channels that need one (a new channel, a demotion or backoff that
    /// ended), channels that delivered before first, then in PMT order.
    fn choose(
        &self,
        fit: &[u16],
        now: Instant,
        stale_after: Duration,
        retry_for: Duration,
    ) -> Option<ChanId> {
        let ok = |id: &ChanId| fit.contains(&id.pid);
        if let Some(p) = self.fresh_preferred(fit, now, stale_after)
            && self.channels[&p].needs_request(now, retry_for)
        {
            return Some(p);
        }
        if self
            .channels
            .iter()
            .any(|(id, c)| ok(id) && c.in_flight.is_some() && Some(*id) != self.preferred)
        {
            return None;
        }
        self.channels
            .iter()
            .filter(|(id, c)| ok(id) && c.needs_request(now, retry_for))
            .min_by_key(|(_, c)| (c.hist.last_found.is_none(), c.order))
            .map(|(id, _)| *id)
    }
}

/// Who waits for a request: input, group (key slot) and channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Waiter {
    input: u64,
    group: u64,
    chan: ChanId,
}

/// The queue tag of a waiter's jobs: a newer ECM of the same channel replaces a queued one.
fn tag_of(w: Waiter) -> u64 {
    w.group.rotate_left(32) ^ ((u64::from(w.chan.pid) << 16) | u64::from(w.chan.sub))
}

#[derive(Debug)]
struct InputState {
    spec: CamInputSpec,
    stats: Arc<CamInputStats>,
    /// The stage taps this input (it is on air); only then is anything asked for it.
    on_air: bool,
    active: usize,
    /// Failures in a row of each softcam of `cams` (whichever leg it was in `parallel` mode).
    fails: Vec<u32>,
    benched: Vec<Option<Instant>>,
    /// The softcams of `cams` the input failed over from (a switch back to one of them, or to
    /// the primary, is a recovery; a switch for another CAID is not).
    left: Vec<bool>,
    /// Why each softcam of `cams` last failed (for the event and the status line).
    why: Vec<Option<EcmFailure>>,
    /// When the input left its primary softcam (Unix ms) while a backup is in charge.
    away_since: Option<u64>,
    skip_left: u32,
    groups: HashMap<u64, GroupState>,
    /// The key slots of the input's routing (`None` until the first routing).
    known: Option<Vec<u64>>,
    emm_recent: VecDeque<u64>,
    emm_window: (Option<Instant>, u32),
}

/// One request of an ECM to one softcam (two in `parallel` mode).
#[derive(Debug)]
struct Leg {
    job: u64,
    cam: String,
    /// Key of the client that holds the job.
    client: u64,
    /// The softcam answered (or the request was given up).
    done: bool,
}

#[derive(Debug)]
struct Inflight {
    legs: Vec<Leg>,
    sent: Instant,
    waiters: Vec<Waiter>,
    /// A leg delivered control words and the waiters have them; the other leg is still out
    /// and only counts for the health of its softcam.
    resolved: bool,
    /// A leg answered without control words (empty or refused) while the other was still out:
    /// the verdict of the request (and the softcam that gave it) when no leg delivers.
    verdict: Option<(EcmFailure, String)>,
}

/// Why a job could not be handed to a softcam.
enum SendFail {
    /// No connected softcam of the input accepts the CAID.
    NoCam,
    /// The connection's command queue is full; nothing was sent.
    Busy,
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
    /// ECMs a softcam answered without control words, until when that answer stands (shared
    /// by the inputs that use the softcam).
    negative: HashMap<(String, EcmKey), Instant>,
    inflight: HashMap<EcmKey, Inflight>,
    jobs: HashMap<u64, EcmKey>,
    cancel: CancellationToken,
}

/// The source name of the answers of a `parallel` pair (not a valid softcam id: those are
/// non-empty words without control characters).
const PAIR_SOURCE: &str = "\u{0}pair";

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

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Publishes a softcam event of input `st` on the stream event bus (if there is one).
fn emit(
    events: Option<&StreamEvents>,
    st: &InputState,
    kind: StreamEventKind,
    from: &str,
    reason: String,
) {
    if let Some(events) = events {
        events.send(StreamEvent {
            stream: StreamId::new(&st.spec.stream),
            kind,
            input: Some(st.spec.input.clone()),
            from: Some(from.to_owned()),
            reason,
            at_ms: now_ms(),
            switch: None,
        });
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
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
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
                _ = purge.tick() => self.purge(Instant::now()),
                _ = tick.tick() => self.tick(Instant::now()),
            }
        }
        let mut reg = lock(&self.registry);
        reg.shared.clear();
        reg.split.clear();
    }

    fn purge(&mut self, now: Instant) {
        self.cache.purge(now);
        self.negative.retain(|_, t| now < *t);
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
                        on_air: true,
                        active: 0,
                        fails: vec![0; n],
                        benched: vec![None; n],
                        left: vec![false; n],
                        why: vec![None; n],
                        away_since: None,
                        groups: HashMap::new(),
                        known: None,
                        emm_recent: VecDeque::new(),
                        emm_window: (None, 0),
                    },
                );
            }
            Ctl::Activate(id) => {
                if let Some(st) = self.inputs.get_mut(&id) {
                    st.skip_left = st.spec.skip_ecm;
                    st.on_air = true;
                }
            }
            Ctl::Deactivate(id) => {
                if let Some(st) = self.inputs.get_mut(&id) {
                    st.on_air = false;
                }
            }
            Ctl::Groups(id, keep) => {
                if let Some(st) = self.inputs.get_mut(&id) {
                    st.groups.retain(|gid, _| keep.contains(gid));
                    st.known = Some(keep.clone());
                }
                for f in self.inflight.values_mut() {
                    f.waiters
                        .retain(|w| w.input != id || keep.contains(&w.group));
                }
            }
            Ctl::Detach(id) => {
                self.inputs.remove(&id);
                lock(&self.registry).split.retain(|(i, _), _| *i != id);
                for f in self.inflight.values_mut() {
                    f.waiters.retain(|w| w.input != id);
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
        reg.sched.retain(|id, _| ids.contains(id));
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

    /// How long an earlier softcam must be connected before input `st` uses it again.
    fn return_after(&self, st: &InputState) -> Duration {
        st.spec.return_after.unwrap_or(self.opts.return_after)
    }

    /// The index of the softcam that would take an ECM of `caid` for input `iid` now
    /// (failover rules in the module docs).
    fn pick(&self, reg: &Registry, iid: u64, caid: u16, now: Instant) -> Option<usize> {
        self.pick_nth(reg, iid, caid, now, &[], true)
    }

    /// Like [`Self::pick`], skipping the softcams in `exclude` (the first leg of a `parallel`
    /// input); `fallback` accepts a benched softcam when nothing else is left (only for the
    /// first leg).
    fn pick_nth(
        &self,
        reg: &Registry,
        iid: u64,
        caid: u16,
        now: Instant,
        exclude: &[usize],
        fallback: bool,
    ) -> Option<usize> {
        let st = self.inputs.get(&iid)?;
        let n = st.spec.cams.len();
        let return_after = self.return_after(st);
        let benched = |i: usize| st.benched[i].is_some_and(|t| now < t);
        let skip = |i: usize| exclude.contains(&i);
        (0..n)
            .find(|&i| {
                !skip(i)
                    && !benched(i)
                    && usable(
                        reg,
                        iid,
                        &st.spec.cams[i],
                        Some(caid),
                        now,
                        (i < st.active).then_some(return_after),
                    )
            })
            // Everything is benched: rather a softcam that failed than none.
            .or_else(|| {
                fallback
                    .then(|| {
                        (0..n).find(|&i| {
                            !skip(i) && usable(reg, iid, &st.spec.cams[i], Some(caid), now, None)
                        })
                    })
                    .flatten()
            })
    }

    /// The index of the softcam that takes ECMs of `caid` for input `iid` now (see
    /// [`Self::pick`]); it becomes the softcam in charge. A switch away from a softcam that
    /// failed (benched, or no longer connected) to a later one is a failover, and a switch
    /// back to one the input failed over from (or to the primary) a recovery; both raise
    /// their event. A switch only because the ECM has another CAID raises nothing.
    fn take_charge(&mut self, reg: &Registry, iid: u64, caid: u16, now: Instant) -> Option<usize> {
        let i = self.pick(reg, iid, caid, now)?;
        let events = self.opts.events.clone();
        let st = self.inputs.get_mut(&iid)?;
        if i != st.active {
            let (from, to) = (st.spec.cams[st.active].clone(), st.spec.cams[i].clone());
            tracing::info!(
                stream = %st.spec.stream, input = %st.spec.input, from = %from, to = %to,
                "softcam switch"
            );
            let was = st.active;
            let gone = !usable(reg, iid, &from, None, now, None);
            // The previous softcam failed (it answered badly too often, or its connection is
            // gone), as opposed to a switch because this ECM has another CAID.
            let failover = i > was && (st.benched[was].is_some_and(|t| now < t) || gone);
            st.active = i;
            st.fails[i] = 0;
            inc(&st.stats.cam_switches);
            for gs in st.groups.values_mut() {
                gs.switch_cam(&from, &to);
            }
            if failover {
                let why = if gone {
                    EcmFailure::ConnectionLost
                } else {
                    st.why[was].unwrap_or(EcmFailure::ConnectionLost)
                };
                st.left[was] = true;
                let since = *st.away_since.get_or_insert_with(now_ms);
                let primary = st.spec.cams[0].clone();
                let primary_why = if was == 0 {
                    why
                } else if !usable(reg, iid, &primary, None, now, None) {
                    EcmFailure::ConnectionLost
                } else {
                    st.why[0].unwrap_or(EcmFailure::ConnectionLost)
                };
                *lock(&st.stats.failover) = Some(CamFailover {
                    since_ms: since,
                    primary,
                    reason: primary_why,
                });
                emit(
                    events.as_ref(),
                    st,
                    StreamEventKind::SoftcamFailover,
                    &from,
                    format!("Softcam {to} took over: {from} {}", why.phrase()),
                );
            } else if i < was && st.away_since.is_some() && (i == 0 || st.left[i]) {
                st.left[i] = false;
                if i == 0 {
                    st.left.fill(false);
                    st.away_since = None;
                    *lock(&st.stats.failover) = None;
                }
                emit(
                    events.as_ref(),
                    st,
                    StreamEventKind::SoftcamRecovered,
                    &from,
                    format!("Softcam {to} is in charge again (was {from})"),
                );
            }
        }
        let id = &st.spec.cams[i];
        if st.stats.active.load().as_deref().is_none_or(|a| **a != *id) {
            st.stats.active.store(Some(Arc::new(id.clone())));
        }
        Some(i)
    }

    /// Sends `job` over the connection of softcam `id` for input `iid` (a `split_cam` one is
    /// opened when it does not exist yet). Returns the key of the client that holds the job.
    fn hand_over(
        &self,
        reg: &mut Registry,
        iid: u64,
        id: &str,
        job: EcmJob,
    ) -> Result<u64, SendFail> {
        let split = reg.configs.get(id).is_some_and(|c| c.split_cam);
        if split && !reg.split.contains_key(&(iid, id.to_owned())) {
            let cfg = reg.configs.get(id).cloned().ok_or(SendFail::NoCam)?;
            let c = self.spawn_client(&cfg, reg).ok_or(SendFail::NoCam)?;
            reg.split.insert((iid, id.to_owned()), c);
        }
        let client = if split {
            reg.split.get(&(iid, id.to_owned()))
        } else {
            reg.shared.get(id)
        }
        .ok_or(SendFail::NoCam)?;
        let key = client.key();
        if client.ecm(job) {
            Ok(key)
        } else {
            Err(SendFail::Busy)
        }
    }

    /// The softcam that takes the second request of a `parallel` input: the next one by the
    /// failover rules that takes ECMs of `caid`, other than the first leg's `first`, and has
    /// not answered this ECM empty (`use_cache`).
    fn other_leg(
        &self,
        reg: &Registry,
        iid: u64,
        caid: u16,
        first: &str,
        (key, use_cache): (EcmKey, bool),
        now: Instant,
    ) -> Option<usize> {
        let st = self.inputs.get(&iid)?;
        let mut exclude: Vec<usize> = st
            .spec
            .cams
            .iter()
            .position(|c| c == first)
            .into_iter()
            .collect();
        loop {
            let i = self.pick_nth(reg, iid, caid, now, &exclude, false)?;
            if !(use_cache && self.answered_empty(&st.spec.cams[i], key, now)) {
                return Some(i);
            }
            exclude.push(i);
        }
    }

    /// Hands `job` to softcam `idx` of input `iid`'s `cams`. Returns the key of its client.
    fn send_to(&self, iid: u64, idx: usize, job: EcmJob) -> Result<u64, SendFail> {
        let registry = Arc::clone(&self.registry);
        let mut reg = lock(&registry);
        let id = self
            .inputs
            .get(&iid)
            .and_then(|st| st.spec.cams.get(idx))
            .cloned()
            .ok_or(SendFail::NoCam)?;
        self.hand_over(&mut reg, iid, &id, job)
    }

    /// Whether softcam `cam` answered `key` without control words moments ago (the shared
    /// negative answers).
    fn answered_empty(&self, cam: &str, key: EcmKey, now: Instant) -> bool {
        self.negative
            .get(&(cam.to_owned(), key))
            .is_some_and(|t| now < *t)
    }

    /// Forgets a request in flight and the jobs of its legs. An answer that is still out for
    /// it (the late leg of a `parallel` request) then finds no job and is ignored: it no
    /// longer counts for the health of its softcam (a fresh request replaces it).
    fn drop_inflight(&mut self, key: &EcmKey) {
        if let Some(f) = self.inflight.remove(key) {
            for l in &f.legs {
                self.jobs.remove(&l.job);
            }
        }
    }

    fn chan_mut(&mut self, w: Waiter) -> Option<&mut Channel> {
        self.inputs
            .get_mut(&w.input)?
            .groups
            .get_mut(&w.group)?
            .channels
            .get_mut(&w.chan)
    }

    /// Counts an ECM of input `iid` that was not sent: a repeat (`deduped`) or one that waits
    /// (backoff, demotion, or another channel in charge), also for the softcam in charge.
    fn not_sent(&self, iid: u64, deduped: bool) {
        let Some(st) = self.inputs.get(&iid) else {
            return;
        };
        inc(if deduped {
            &st.stats.deduped
        } else {
            &st.stats.suppressed
        });
        if let Some(cam) = st.spec.cams.get(st.active) {
            let mut reg = lock(&self.registry);
            let c = reg.sched.entry(cam.clone()).or_default();
            if deduped {
                c.deduped += 1;
            } else {
                c.suppressed += 1;
            }
        }
    }

    /// Asks for `key` on behalf of `w`: from the cache (with `use_cache`, also the answers
    /// without control words), by joining a request in flight, or with a new request.
    fn request(
        &mut self,
        w: Waiter,
        key: EcmKey,
        route: Route,
        section: &[u8],
        use_cache: bool,
        now: Instant,
    ) {
        let Some(st) = self.inputs.get(&w.input) else {
            return;
        };
        let stats = Arc::clone(&st.stats);
        let cam = st.spec.cams.get(st.active).cloned();
        let parallel = st.spec.mode == CamMode::Parallel;
        if use_cache && let Some(cw) = self.cache.get(&key, now) {
            inc(&stats.cache_hits);
            self.found(w, key, &cw, None, cam.as_deref(), now);
            return;
        }
        if use_cache
            && let Some(cam) = cam
            && self.answered_empty(&cam, key, now)
            // With two legs the other softcam may still have an answer.
            && (!parallel || {
                let reg = lock(&self.registry);
                self.other_leg(&reg, w.input, route.caid, &cam, (key, use_cache), now)
                    .is_none()
            })
        {
            // Another input asked this ECM moments ago: the same answer, without a request.
            self.not_sent(w.input, true);
            self.answer_failed(w, key, EcmFailure::NotFound, (&cam, &[&cam]), now);
            return;
        }
        if self.inflight.get(&key).is_some_and(|f| f.resolved) {
            // Answered by one leg already; its other leg only waits to be counted. A request
            // that skips the cache (a wrong key) starts afresh.
            self.drop_inflight(&key);
        }
        if let Some(f) = self.inflight.get_mut(&key) {
            if !f.waiters.contains(&w) {
                f.waiters.push(w);
                inc(&stats.joined);
            }
            if let Some(ch) = self.chan_mut(w) {
                ch.in_flight = Some(key);
            }
            return;
        }
        let urgent = self
            .inputs
            .get(&w.input)
            .and_then(|st| st.groups.get(&w.group))
            .is_some_and(|gs| gs.preferred == Some(w.chan))
            && self.chan_mut(w).is_some_and(|ch| ch.hist.fails == 0);
        // The softcams to ask: the one in charge, and in `parallel` mode the next one. A
        // softcam that answered this ECM empty moments ago is not asked again (the other one
        // then goes alone).
        let targets: Option<Vec<usize>> = {
            let registry = Arc::clone(&self.registry);
            let reg = lock(&registry);
            self.take_charge(&reg, w.input, route.caid, now)
                .map(|first| {
                    let Some(st) = self.inputs.get(&w.input) else {
                        return Vec::new();
                    };
                    let first_id = &st.spec.cams[first];
                    let mut t = Vec::with_capacity(2);
                    if !(parallel && use_cache && self.answered_empty(first_id, key, now)) {
                        t.push(first);
                    }
                    if parallel
                        && let Some(o) = self.other_leg(
                            &reg,
                            w.input,
                            route.caid,
                            first_id,
                            (key, use_cache),
                            now,
                        )
                    {
                        t.push(o);
                    }
                    t
                })
        };
        let Some(targets) = targets else {
            // Nothing went out; the tick asks again once a softcam can take it.
            let first = self
                .chan_mut(w)
                .is_some_and(|ch| !std::mem::replace(&mut ch.stalled, true));
            if first {
                inc(&stats.no_cam);
                self.outage(w, EcmFailure::NoSoftcam, None, now);
            }
            return;
        };
        let ej = EcmJob {
            id: 0,
            tag: tag_of(w),
            urgent,
            route,
            section: section.to_vec(),
        };
        let mut legs = Vec::with_capacity(targets.len());
        let mut busy = false;
        for idx in targets {
            // Each leg goes through the per-connection cap and queue like any request; a
            // second leg that cannot go out leaves the first one alone.
            let job = self.next.fetch_add(1, Ordering::Relaxed);
            let ej = EcmJob {
                id: job,
                ..ej.clone()
            };
            match self.send_to(w.input, idx, ej) {
                Ok(client) => {
                    inc(&stats.requests);
                    self.jobs.insert(job, key);
                    let cam = self
                        .inputs
                        .get(&w.input)
                        .map(|st| st.spec.cams[idx].clone())
                        .unwrap_or_default();
                    legs.push(Leg {
                        job,
                        cam,
                        client,
                        done: false,
                    });
                }
                Err(SendFail::Busy) => {
                    inc(&stats.busy);
                    busy = true;
                }
                Err(SendFail::NoCam) => {}
            }
        }
        if legs.is_empty() {
            // Nothing went out; the tick asks again.
            let first = self
                .chan_mut(w)
                .is_some_and(|ch| !std::mem::replace(&mut ch.stalled, true));
            if first && !busy {
                inc(&stats.no_cam);
                self.outage(w, EcmFailure::NoSoftcam, None, now);
            }
            return;
        }
        if let Some(ch) = self.chan_mut(w) {
            ch.stalled = false;
            ch.in_flight = Some(key);
        }
        self.inflight.insert(
            key,
            Inflight {
                legs,
                sent: now,
                waiters: vec![w],
                resolved: false,
                verdict: None,
            },
        );
    }

    /// Asks for the newest ECM of the channel that group `gid` of input `iid` should ask now,
    /// if it needs a request (see [`GroupState::choose`]). Inputs off air ask nothing.
    fn drive(&mut self, iid: u64, gid: u64, now: Instant) {
        let Some(group) = self
            .inputs
            .get(&iid)
            .filter(|st| st.on_air)
            .and_then(|st| st.groups.get(&gid))
            .map(|gs| Arc::clone(&gs.group))
        else {
            return;
        };
        let fit = self.fit_pids(iid, &group, now);
        let (stale_after, retry_for) = (self.opts.demote_for, self.opts.retry_for);
        let Some(gs) = self.inputs.get(&iid).and_then(|st| st.groups.get(&gid)) else {
            return;
        };
        let Some(chan) = gs.choose(&fit, now, stale_after, retry_for) else {
            return;
        };
        let Some(ch) = gs
            .channels
            .get(&chan)
            .filter(|c| c.needs_request(now, retry_for))
        else {
            return;
        };
        let l = ch.latest.clone();
        // The one retry after an empty answer must reach the softcam again.
        let use_cache = ch.hist.retried != Some(l.key);
        let w = Waiter {
            input: iid,
            group: gid,
            chan,
        };
        self.request(w, l.key, l.route, &l.section, use_cache, now);
    }

    /// Every tick: gives up requests whose client is gone (or that are far too old), asks
    /// what waited (backoff over, a softcam connected) and logs a summary of key slots that
    /// have been without control words for a while.
    fn tick(&mut self, now: Instant) {
        let lost: Vec<(u64, u64)> = {
            let reg = lock(&self.registry);
            let alive: Vec<u64> = reg
                .shared
                .values()
                .chain(reg.split.values())
                .map(CamClient::key)
                .collect();
            self.inflight
                .values()
                .flat_map(|f| {
                    let stale = now.saturating_duration_since(f.sent) > INFLIGHT_MAX;
                    f.legs
                        .iter()
                        .filter(|l| !l.done && (stale || !alive.contains(&l.client)))
                        .map(|l| (l.client, l.job))
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        for (client, id) in lost {
            self.on_reply(EcmReply {
                client,
                id,
                outcome: EcmOutcome::Down,
                elapsed: Duration::ZERO,
            });
        }
        let all: Vec<(u64, u64)> = self
            .inputs
            .iter()
            .filter(|(_, st)| st.on_air)
            .flat_map(|(i, st)| st.groups.keys().map(move |g| (*i, *g)))
            .collect();
        for (i, g) in all {
            self.drive(i, g, now);
        }
        let every = self.opts.summary_every;
        for st in self.inputs.values_mut() {
            for gs in st.groups.values_mut() {
                if let Some(o) = gs.outage.as_mut()
                    && now.saturating_duration_since(o.logged) >= every
                {
                    o.logged = now;
                    tracing::warn!(
                        stream = %st.spec.stream, input = %st.spec.input,
                        "still no control words after {} s ({} failed answers; last: {})",
                        now.saturating_duration_since(o.since).as_secs(), o.failures, o.reason
                    );
                }
            }
        }
    }

    /// An answer with control words for `key`: the channel becomes the preferred one (unless
    /// another one delivers already: then it is left alone, so the source of the keys does not
    /// change), and the keys go into the slot unless the channel has moved on to newer ECMs.
    /// The keys carry the identity of their source (softcam `cam` and ECM PID), so the stage
    /// can trust a changed half from a source that already proved itself (lead decision 6).
    fn found(
        &mut self,
        w: Waiter,
        key: EcmKey,
        cw: &[u8; 16],
        ms: Option<u64>,
        cam: Option<&str>,
        now: Instant,
    ) {
        let group = self
            .inputs
            .get(&w.input)
            .and_then(|st| st.groups.get(&w.group))
            .map(|gs| Arc::clone(&gs.group));
        let fit = group
            .map(|g| self.fit_pids(w.input, &g, now))
            .unwrap_or_default();
        let demote_for = self.opts.demote_for;
        let Some(st) = self.inputs.get_mut(&w.input) else {
            return;
        };
        inc(&st.stats.ok);
        if let Some(ms) = ms {
            st.stats.last_ms.store(ms + 1, Ordering::Relaxed);
        }
        let Some(gs) = st.groups.get_mut(&w.group) else {
            return;
        };
        let other = gs
            .fresh_preferred(&fit, now, demote_for)
            .filter(|p| *p != w.chan);
        let Some(ch) = gs.channels.get_mut(&w.chan) else {
            return;
        };
        if ch.in_flight == Some(key) {
            ch.in_flight = None;
        }
        ch.stalled = false;
        ch.hist = History {
            done: Some(key),
            last_found: Some(now),
            ..History::default()
        };
        if other.is_some() {
            // A second channel that works: parked, so only one is asked.
            ch.hist.demoted = true;
            ch.hist.not_before = Some(now + demote_for);
            return;
        }
        let fresh = ch.recent.contains(&key);
        if gs.preferred != Some(w.chan) {
            tracing::debug!(
                stream = %st.spec.stream, input = %st.spec.input,
                pid = w.chan.pid, channel = w.chan.sub, "ECM channel with control words"
            );
            gs.preferred = Some(w.chan);
        }
        if !fresh {
            return;
        }
        st.stats.ecm.store(
            (u64::from(key.caid) << 16) | u64::from(w.chan.pid) | (1 << 32),
            Ordering::Relaxed,
        );
        // In `parallel` mode the two softcams of the pair read the same card: their answers
        // are one source (per ECM PID), so the stage does not treat the half the other leg
        // won as a stranger's key at the next parity change.
        let parallel = st.spec.mode == CamMode::Parallel;
        match cam {
            Some(_) if parallel => gs
                .group
                .slot
                .set_from(key_pair(cw), source_id(PAIR_SOURCE, w.chan.pid)),
            Some(cam) => gs
                .group
                .slot
                .set_from(key_pair(cw), source_id(cam, w.chan.pid)),
            None => gs.group.slot.set(key_pair(cw)),
        }
        gs.applied = Some((w.chan, key));
        if let Some(o) = gs.outage.take() {
            tracing::info!(
                stream = %st.spec.stream, input = %st.spec.input,
                "control words again after {} s",
                now.saturating_duration_since(o.since).as_secs()
            );
        }
        if st.groups.values().all(|g| g.outage.is_none()) {
            st.stats.failure.store(0, Ordering::Relaxed);
        }
    }

    /// Whether a softcam of input `iid` other than those in `tried` (every leg of the request)
    /// could take a request now (connected, not benched): then a timed-out ECM is asked again
    /// at once, so the failover over `cams` takes a few ECM timeouts, not a backoff.
    fn other_cam(&self, iid: u64, tried: &[&str], caid: u16, now: Instant) -> bool {
        let Some(st) = self.inputs.get(&iid) else {
            return false;
        };
        let reg = lock(&self.registry);
        st.spec.cams.iter().enumerate().any(|(i, id)| {
            !tried.contains(&id.as_str())
                && !st.benched[i].is_some_and(|t| now < t)
                && usable(&reg, iid, id, Some(caid), now, None)
        })
    }

    /// An answer without control words for `key` (an empty answer, or one taken from the
    /// shared negative answers): handled like a failed answer, and it counts as a failure of
    /// softcam `cam` (the one that gave it) only when no channel of the slot can deliver.
    /// `tried`: the softcams the request went to.
    fn answer_failed(
        &mut self,
        w: Waiter,
        key: EcmKey,
        failure: EcmFailure,
        (cam, tried): (&str, &[&str]),
        now: Instant,
    ) {
        if self.failed(w, key, failure, (cam, tried), now) {
            self.fail(w.input, cam, failure, now);
        }
    }

    /// A failed answer (`failure`) for `key`. Returns whether the slot is now without control
    /// words (no other channel delivers or may still deliver).
    ///
    /// - The channel in charge, when it delivered within `demote_for`, gets one retry of the
    ///   same ECM after `backoff_first` (a passing empty answer must not cost a crypto period),
    ///   and keeps its place meanwhile.
    /// - Otherwise an ECM answered without control words is not sent again while it is
    ///   current (a timed-out one is, after the wait), and the channel waits: demoted for
    ///   `demote_for` when another channel the softcams accept may deliver and this one has
    ///   not delivered lately, else a backoff that doubles from `backoff_first` up to
    ///   `backoff_max`.
    /// - A timeout while a softcam the request did not go to (`tried`: its legs) can take
    ///   over does not wait (softcam failover).
    fn failed(
        &mut self,
        w: Waiter,
        key: EcmKey,
        failure: EcmFailure,
        (cam, tried): (&str, &[&str]),
        now: Instant,
    ) -> bool {
        if failure == EcmFailure::Timeout && self.other_cam(w.input, tried, key.caid, now) {
            if let Some(ch) = self.chan_mut(w)
                && ch.in_flight == Some(key)
            {
                ch.in_flight = None;
            }
            return true;
        }
        let Some(group) = self
            .inputs
            .get(&w.input)
            .and_then(|st| st.groups.get(&w.group))
            .map(|gs| Arc::clone(&gs.group))
        else {
            return false;
        };
        let fit = self.fit_pids(w.input, &group, now);
        let (demote_for, first, max) = (
            self.opts.demote_for,
            self.opts.backoff_first,
            self.opts.backoff_max,
        );
        let Some(st) = self.inputs.get_mut(&w.input) else {
            return false;
        };
        let Some(gs) = st.groups.get_mut(&w.group) else {
            return false;
        };
        let in_charge = gs.preferred == Some(w.chan);
        let Some(ch) = gs.channels.get_mut(&w.chan) else {
            return false;
        };
        if ch.in_flight == Some(key) {
            ch.in_flight = None;
        }
        let lately = ch
            .hist
            .last_found
            .is_some_and(|t| now.saturating_duration_since(t) < demote_for);
        if failure != EcmFailure::Timeout && in_charge && lately && ch.hist.retried != Some(key) {
            ch.hist.retried = Some(key);
            ch.hist.not_before = Some(now + first);
            tracing::debug!(
                stream = %st.spec.stream, input = %st.spec.input, softcam = %cam,
                pid = w.chan.pid, channel = w.chan.sub, reason = %failure,
                "no control words for an ECM: asking once more"
            );
            return false;
        }
        let was_preferred = gs.preferred == Some(w.chan);
        if was_preferred {
            gs.preferred = None;
            if failure != EcmFailure::Timeout {
                // The channel in charge answered empty (the subscription may have moved): the
                // demoted ones may be tried again. A timeout says nothing about them.
                for (id, c) in &mut gs.channels {
                    if *id != w.chan && c.hist.demoted {
                        c.hist.demoted = false;
                        c.hist.not_before = None;
                        c.hist.demotions = 0;
                    }
                }
            }
        }
        let others = gs.channels.iter().any(|(id, c)| {
            *id != w.chan && fit.contains(&id.pid) && !(c.hist.demoted && c.waiting(now))
        });
        let Some(ch) = gs.channels.get_mut(&w.chan) else {
            return false;
        };
        if failure == EcmFailure::Timeout {
            ch.hist.timed_out = Some(key);
        } else {
            ch.hist.done = Some(key);
        }
        ch.hist.fails = ch.hist.fails.saturating_add(1);
        // Only the channel that was in charge keeps its place (a backoff); any other is
        // demoted while another channel may deliver.
        let wait = if others && !(was_preferred && lately) {
            ch.hist.demoted = true;
            if ch.hist.last_found.is_some() {
                demote_for
            } else {
                // Never delivered: each demotion lasts twice as long, up to ten times.
                let d = demote_for
                    .saturating_mul(1 << ch.hist.demotions.min(4))
                    .min(demote_for.saturating_mul(10));
                ch.hist.demotions = ch.hist.demotions.saturating_add(1);
                d
            }
        } else {
            ch.hist.demoted = false;
            first
                .saturating_mul(1 << (ch.hist.fails - 1).min(16))
                .min(max.max(first))
        };
        ch.hist.not_before = Some(now + wait);
        tracing::debug!(
            stream = %st.spec.stream, input = %st.spec.input, softcam = %cam,
            pid = w.chan.pid, channel = w.chan.sub, reason = %failure,
            demoted = ch.hist.demoted, wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
            "no control words for an ECM"
        );
        self.outage(w, failure, Some(cam), now)
    }

    /// Records that the slot of `w` got no control words for `failure`, unless another channel
    /// delivers or one the softcams accept and nobody asked yet may. Logs once per change of
    /// state. Returns whether the slot is in that state.
    fn outage(&mut self, w: Waiter, failure: EcmFailure, cam: Option<&str>, now: Instant) -> bool {
        let Some(group) = self
            .inputs
            .get(&w.input)
            .and_then(|st| st.groups.get(&w.group))
            .map(|gs| Arc::clone(&gs.group))
        else {
            return false;
        };
        let fit = self.fit_pids(w.input, &group, now);
        let Some(st) = self.inputs.get_mut(&w.input) else {
            return false;
        };
        let Some(gs) = st.groups.get_mut(&w.group) else {
            return false;
        };
        if gs.preferred.is_some_and(|p| p != w.chan) {
            return false;
        }
        let untried = gs
            .channels
            .iter()
            .any(|(id, c)| *id != w.chan && fit.contains(&id.pid) && c.untried(now));
        if untried && failure != EcmFailure::NoSoftcam {
            return false;
        }
        st.stats.failure.store(failure.code(), Ordering::Relaxed);
        let cam = cam.unwrap_or("-");
        let changed = match &mut gs.outage {
            None => {
                gs.outage = Some(Outage {
                    since: now,
                    reason: failure,
                    logged: now,
                    failures: 1,
                });
                true
            }
            Some(o) => {
                o.failures += 1;
                let changed = o.reason != failure;
                if changed {
                    o.reason = failure;
                    o.logged = now;
                }
                changed
            }
        };
        if changed {
            if failure == EcmFailure::NoSoftcam {
                // The connection logs its own warnings.
                tracing::info!(
                    stream = %st.spec.stream, input = %st.spec.input,
                    "no control words: {failure}"
                );
            } else {
                tracing::warn!(
                    stream = %st.spec.stream, input = %st.spec.input, softcam = %cam,
                    "no control words: softcam answered {failure}"
                );
            }
        }
        true
    }

    /// The ECM PIDs of a group whose CAID a connected softcam of the input accepts (all of
    /// them when none fits, so something is tried once a softcam connects).
    fn fit_pids(&self, iid: u64, group: &Group, now: Instant) -> Vec<u16> {
        let Some(st) = self.inputs.get(&iid) else {
            return Vec::new();
        };
        let reg = lock(&self.registry);
        let fit: Vec<u16> = group
            .candidates
            .iter()
            .filter(|c| {
                st.spec
                    .cams
                    .iter()
                    .any(|id| usable(&reg, iid, id, Some(c.caid), now, None))
            })
            .map(|c| c.pid)
            .collect();
        if fit.is_empty() {
            group.candidates.iter().map(|c| c.pid).collect()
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
            } => self.ecm(input, &group, pid, route, section, now),
            Work::Emm {
                input,
                caid,
                section,
            } => self.emm(input, caid, &section, now),
        }
    }

    /// One ECM section from the stage (new content on its PID; with several channels on a
    /// PID a section may repeat one seen before).
    fn ecm(
        &mut self,
        input: u64,
        group: &Arc<Group>,
        pid: u16,
        route: Route,
        section: Vec<u8>,
        now: Instant,
    ) {
        let split = self.inputs.get(&input).is_some_and(|st| {
            let reg = lock(&self.registry);
            st.spec
                .cams
                .iter()
                .any(|id| reg.configs.get(id).is_some_and(|c| c.split_cam))
        });
        let key = EcmKey::of(route.caid, &section);
        let key = if split { key.scoped(input) } else { key };
        let chan = ChanId {
            pid,
            sub: sub_channel(route.caid, &section),
        };
        let fit = self.fit_pids(input, group, now);
        let (stale_after, retry_for) = (self.opts.demote_for, self.opts.retry_for);
        let Some(st) = self.inputs.get_mut(&input) else {
            return;
        };
        let gid = group.id;
        if st.known.as_ref().is_some_and(|k| !k.contains(&gid)) {
            // Queued before the routing dropped that key slot.
            return;
        }
        let gs = st
            .groups
            .entry(gid)
            .or_insert_with(|| GroupState::new(Arc::clone(group)));
        if !Arc::ptr_eq(&gs.group, group) {
            gs.set_group(Arc::clone(group));
        }
        let latest = Latest {
            key,
            route,
            section: Arc::from(section),
        };
        match gs.channels.get_mut(&chan) {
            Some(ch) if ch.latest.key == key => {
                // The current ECM again: answered, in flight, or waiting already.
                self.not_sent(input, true);
                return;
            }
            Some(ch) => ch.update(latest, now),
            None => {
                let order = group
                    .candidates
                    .iter()
                    .position(|c| c.pid == pid)
                    .unwrap_or(usize::MAX);
                if gs.channels.len() >= MAX_CHANNELS {
                    // Keep the map small even if a CA system varies the channel bytes: the
                    // channel that changed longest ago goes (never the preferred one).
                    let oldest = gs
                        .channels
                        .iter()
                        .filter(|(id, _)| Some(**id) != gs.preferred)
                        .min_by_key(|(_, c)| c.changed)
                        .map(|(id, _)| *id);
                    if let Some(id) = oldest {
                        gs.channels.remove(&id);
                    }
                }
                gs.channels
                    .insert(chan, Channel::new((order, gs.seen), latest, now));
                gs.seen += 1;
            }
        }
        if st.skip_left > 0 && gs.choose(&fit, now, stale_after, retry_for) == Some(chan) {
            st.skip_left -= 1;
            inc(&st.stats.skipped);
            if let Some(ch) = gs.channels.get_mut(&chan) {
                ch.hist.done = Some(key);
            }
            return;
        }
        self.drive(input, gid, now);
        let asked = self
            .chan_mut(Waiter {
                input,
                group: gid,
                chan,
            })
            .is_some_and(|ch| ch.in_flight == Some(key) || ch.hist.done == Some(key) || ch.stalled);
        if !asked {
            self.not_sent(input, false);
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

    /// Counts a failure of softcam `cam` for input `iid` (whichever leg it was in `parallel`
    /// mode); `fails_to_switch` in a row bench it for `return_after`, so the next softcam of
    /// `cams` takes over (or joins the pair). `why` is kept for the failover event and the
    /// status line of the input.
    fn fail(&mut self, iid: u64, cam: &str, why: EcmFailure, now: Instant) {
        let limit = self.opts.fails_to_switch;
        let return_after = self.opts.return_after;
        let Some(st) = self.inputs.get_mut(&iid) else {
            return;
        };
        let Some(i) = st.spec.cams.iter().position(|c| c == cam) else {
            return;
        };
        st.why[i] = Some(why);
        st.fails[i] += 1;
        let n = st.fails[i];
        if n >= st.spec.fails_to_switch.unwrap_or(limit).max(1) {
            if st.spec.cams.len() > 1 {
                tracing::warn!(
                    stream = %st.spec.stream, input = %st.spec.input, softcam = %cam,
                    "softcam failed {n} times in a row: {}",
                    if i == st.active { "trying the next one" } else { "left out for now" }
                );
            } else {
                tracing::debug!(
                    stream = %st.spec.stream, input = %st.spec.input, softcam = %cam,
                    "softcam failed {n} times in a row"
                );
            }
            st.benched[i] = Some(now + st.spec.return_after.unwrap_or(return_after));
            st.fails[i] = 0;
        }
    }

    /// Softcam `cam` delivered control words for input `iid`: its run of failures ends.
    fn healthy(&mut self, iid: u64, cam: &str) {
        if let Some(st) = self.inputs.get_mut(&iid)
            && let Some(i) = st.spec.cams.iter().position(|c| c == cam)
        {
            st.fails[i] = 0;
            st.why[i] = None;
        }
    }

    /// The answer of one leg of a request. A request gets one verdict, when its first leg
    /// delivers control words or its last leg is done: with control words every waiter has
    /// them; otherwise an empty or refused answer of any leg is the verdict (the channel then
    /// waits as after any answer without control words), else the last leg's outcome.
    fn on_reply(&mut self, r: EcmReply) {
        let now = Instant::now();
        let Some(key) = self.jobs.remove(&r.id) else {
            return;
        };
        let Some(f) = self.inflight.get_mut(&key) else {
            return;
        };
        let Some(leg) = f.legs.iter().position(|l| l.job == r.id) else {
            return;
        };
        f.legs[leg].done = true;
        let cam = f.legs[leg].cam.clone();
        let tried: Vec<String> = f.legs.iter().map(|l| l.cam.clone()).collect();
        let waiters = f.waiters.clone();
        let resolved = f.resolved;
        let prior = f.verdict.clone();
        let others = f.legs.iter().any(|l| !l.done);
        if !others {
            self.inflight.remove(&key);
        }
        if resolved {
            // The other leg already delivered: this answer only tells how its softcam does.
            self.late_leg(&waiters, key, &cam, &r.outcome, now);
            return;
        }
        let tried: Vec<&str> = tried.iter().map(String::as_str).collect();
        let ms = u64::try_from(r.elapsed.as_millis()).unwrap_or(u64::MAX - 1);
        if let EcmOutcome::Cw(cw) = r.outcome {
            if others && let Some(f) = self.inflight.get_mut(&key) {
                // The first valid control word wins; the other leg is counted when it
                // answers.
                f.resolved = true;
            }
            self.cache.insert(key, cw, now);
            self.negative.remove(&(cam.clone(), key));
            for &w in &waiters {
                self.healthy(w.input, &cam);
                self.found(w, key, &cw, Some(ms), Some(&cam), now);
            }
            self.drive_groups(&waiters, now);
            return;
        }
        // What this leg's answer says about its softcam (and the counters).
        let empty = match r.outcome {
            EcmOutcome::Empty => Some(EcmFailure::NotFound),
            EcmOutcome::Superseded | EcmOutcome::Busy | EcmOutcome::Down | EcmOutcome::Timeout => {
                None
            }
            _ => Some(EcmFailure::Rejected),
        };
        if empty.is_some() {
            self.negative
                .insert((cam.clone(), key), now + self.opts.demote_for);
        }
        for &w in &waiters {
            let Some(st) = self.inputs.get(&w.input) else {
                continue;
            };
            match r.outcome {
                EcmOutcome::Down => inc(&st.stats.failed),
                // A time-out with the other leg still out (or with its empty answer as the
                // verdict) is that softcam's failure, not a failed request.
                EcmOutcome::Timeout if others || prior.is_some() => {
                    inc(&st.stats.leg_timeouts);
                }
                EcmOutcome::Timeout => inc(&st.stats.timeouts),
                EcmOutcome::Empty => inc(&st.stats.empty),
                EcmOutcome::Superseded | EcmOutcome::Busy => {}
                _ => inc(&st.stats.failed),
            }
            match r.outcome {
                // No answer is the softcam's failure, whatever the channel.
                EcmOutcome::Timeout => self.fail(w.input, &cam, EcmFailure::Timeout, now),
                EcmOutcome::Down => self.fail(w.input, &cam, EcmFailure::ConnectionLost, now),
                _ => {}
            }
        }
        if others {
            // The other leg is still out: no verdict yet (an empty answer may be a channel
            // this softcam has no subscription for). An empty answer becomes the verdict if
            // the other leg does not deliver.
            if let Some(failure) = empty
                && let Some(f) = self.inflight.get_mut(&key)
                && f.verdict.is_none()
            {
                f.verdict = Some((failure, cam));
            }
            return;
        }
        // The last leg is done and no leg delivered: the verdict of the request.
        let verdict = prior.or_else(|| empty.map(|e| (e, cam.clone())));
        let mut drive = false;
        match (verdict, r.outcome) {
            (Some((failure, by)), _) => {
                for &w in &waiters {
                    self.answer_failed(w, key, failure, (&by, &tried), now);
                }
                drive = true;
            }
            (None, EcmOutcome::Timeout) => {
                for &w in &waiters {
                    self.failed(w, key, EcmFailure::Timeout, (&cam, &tried), now);
                }
                drive = true;
            }
            (None, EcmOutcome::Down) => {
                for &w in &waiters {
                    // Not the channel's fault: asked again once a softcam can take it.
                    if let Some(ch) = self.chan_mut(w)
                        && ch.in_flight == Some(key)
                    {
                        ch.in_flight = None;
                        ch.stalled = true;
                    }
                    self.outage(w, EcmFailure::ConnectionLost, Some(&cam), now);
                }
            }
            (None, _) => {
                // A newer ECM of the channel took the place, or the queue was full; nothing
                // was sent. The tick asks again (no re-drive here: a full queue would only
                // turn it into a loop).
                for &w in &waiters {
                    if let Some(ch) = self.chan_mut(w)
                        && ch.in_flight == Some(key)
                    {
                        ch.in_flight = None;
                        ch.stalled = true;
                    }
                }
            }
        }
        if drive {
            self.drive_groups(&waiters, now);
        }
    }

    /// Asks again for the groups of `waiters` (once per group).
    fn drive_groups(&mut self, waiters: &[Waiter], now: Instant) {
        let mut groups: Vec<(u64, u64)> = waiters.iter().map(|w| (w.input, w.group)).collect();
        groups.sort_unstable();
        groups.dedup();
        for (i, g) in groups {
            self.drive(i, g, now);
        }
    }

    /// The answer of the second leg of a request that the first leg delivered already: it
    /// feeds the counters and the health of its softcam (a time-out or a lost connection
    /// counts against it, so a softcam that keeps losing the race to a faster one still drops
    /// out of the pair; control words end its run of failures), nothing else.
    fn late_leg(
        &mut self,
        waiters: &[Waiter],
        key: EcmKey,
        cam: &str,
        outcome: &EcmOutcome,
        now: Instant,
    ) {
        let inputs: Vec<u64> = {
            let mut v: Vec<u64> = waiters.iter().map(|w| w.input).collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        match outcome {
            EcmOutcome::Cw(_) => {
                self.negative.remove(&(cam.to_owned(), key));
                for &i in &inputs {
                    self.healthy(i, cam);
                }
            }
            EcmOutcome::Superseded | EcmOutcome::Busy => {}
            EcmOutcome::Timeout | EcmOutcome::Down => {
                let (why, timeout) = if matches!(outcome, EcmOutcome::Timeout) {
                    (EcmFailure::Timeout, true)
                } else {
                    (EcmFailure::ConnectionLost, false)
                };
                for &i in &inputs {
                    if let Some(st) = self.inputs.get(&i) {
                        inc(if timeout {
                            &st.stats.leg_timeouts
                        } else {
                            &st.stats.failed
                        });
                    }
                    self.fail(i, cam, why, now);
                }
            }
            _ => {
                self.negative
                    .insert((cam.to_owned(), key), now + self.opts.demote_for);
                for &i in &inputs {
                    if let Some(st) = self.inputs.get(&i) {
                        inc(&st.stats.empty);
                    }
                }
            }
        }
    }

    /// The stage found the keys of `slot` wrong: drop the cached answer and ask again for the
    /// newest ECM of the channel that delivered them.
    fn bad_key(&mut self, iid: u64, slot: &KeySlot) {
        let now = Instant::now();
        let Some(st) = self.inputs.get_mut(&iid) else {
            return;
        };
        let Some((gid, gs)) = st.groups.iter_mut().find(|(_, g)| g.group.slot.same(slot)) else {
            return;
        };
        let gid = *gid;
        let Some((chan, applied)) = gs.applied.take() else {
            return;
        };
        self.cache.remove(&applied);
        let latest = gs.channels.get_mut(&chan).map(|ch| {
            ch.hist.done = None;
            ch.latest.clone()
        });
        let cam = st.spec.cams.get(st.active).cloned();
        tracing::warn!(
            stream = %st.spec.stream, input = %st.spec.input, ecm = %applied.short(),
            "control words do not descramble the stream: asking again"
        );
        if let Some(cam) = cam {
            self.fail(iid, &cam, EcmFailure::NotFound, now);
        }
        if let Some(l) = latest {
            let w = Waiter {
                input: iid,
                group: gid,
                chan,
            };
            if !self.inflight.contains_key(&l.key) {
                self.request(w, l.key, l.route, &l.section, false, now);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn irdeto_channels_are_told_apart() {
        let s = [0x80, 0x70, 0x10, 0, 0, 0, 0x27, 0x0E, 0];
        assert_eq!(sub_channel(0x0604, &s), 0x270E);
        assert_eq!(sub_channel(0x0500, &s), 0);
        assert_eq!(sub_channel(0x0604, &s[..7]), 0);
    }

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
