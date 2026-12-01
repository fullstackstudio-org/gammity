//! [`SimulcryptService`]: the process-wide side of Simulcrypt. One [`EcmgClient`] per enabled
//! `cas[]` entry and, for entries with `emmg`, one [`EmmgServer`] whose EMMs go out on a
//! broadcast channel that outlives listener restarts. Streams with `scramble` get their
//! [`ScrambleFactory`] from [`SimulcryptService::scrambling`]; a changed `cas[]` entry only
//! reconnects its channel and rebinds its listener ([`SimulcryptService::apply`]), the streams
//! keep running and extend their crypto period meanwhile.

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use gammity_config::model::{Cas, CasFail, EmmgProtocol, Scramble, hex_bytes};
use tokio::sync::broadcast;

use super::mux::{MuxCaScramble, MuxEmmCas, MuxServiceScramble};
use super::psi::CaSignal;
use super::stage::{ScrambleCasSpec, ScrambleFactory, ScrambleSpec, ScrambleStats};
use crate::simulcrypt::{
    EcmgClient, EcmgConfig, EcmgLink, EmmBlock, EmmgClientInfo, EmmgConfig, EmmgServer, EmmgStats,
};

/// First PID of the range automatic ECM and EMM PIDs come from (MUX-AD-6).
pub const AUTO_PID_START: u16 = 0x1F00;
/// Last PID of that range.
pub const AUTO_PID_END: u16 = 0x1FFE;

static NEXT_SERIAL: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
struct Entry {
    /// Unique per started entry: a CA system that is removed and added again is a new one.
    serial: u64,
    config: Cas,
    ecmg: EcmgClient,
    emm_tx: broadcast::Sender<Arc<EmmBlock>>,
    emmg: Option<EmmgServer>,
    emmg_error: Option<String>,
}

/// The state of one CA system, for status and the API (no key material).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CasStatus {
    /// `cas[].id`.
    pub id: String,
    /// The ECMG channel.
    pub ecmg: EcmgLink,
    /// ECMs received over the channel.
    pub ecms: u64,
    /// `CW_provision`s sent.
    pub provisions: u64,
    /// The EMMG listener: its address, or why it could not listen.
    pub emmg: Option<Result<SocketAddr, String>>,
    /// Open EMMG channels.
    pub emmg_channels: u64,
    /// EMM bytes received.
    pub emm_bytes: u64,
    /// ECM streams on the channel now (one per scrambled service).
    pub ecm_streams: u64,
    /// Connections that reached an open channel.
    pub connects: u64,
    /// Failed or lost connections.
    pub failures: u64,
    /// `stream_error` messages from the ECMG.
    pub stream_errors: u64,
    /// The last ECM latency (`CW_provision` to `ECM_response`), microseconds.
    pub latency_last_us: Option<u64>,
    /// Sum and count of all ECM latencies, microseconds.
    pub latency_sum_us: u64,
    /// Number of ECM latencies measured.
    pub latency_count: u64,
    /// ECM latencies per bucket of [`ECM_LATENCY_BUCKETS_MS`](crate::simulcrypt::ECM_LATENCY_BUCKETS_MS) plus one for the rest (not
    /// cumulative).
    pub latency_buckets: [u64; 11],
    /// The EMM generators with an open channel.
    pub emmg_clients: Vec<EmmgClientInfo>,
    /// EMMG connections accepted and refused.
    pub emmg_connections: u64,
    /// EMMG connections refused (allow list, too many).
    pub emmg_refused: u64,
    /// EMM datagrams received and dropped.
    pub emm_datagrams: u64,
    /// EMM datagrams dropped (too large, unknown client).
    pub emm_dropped: u64,
}

/// What [`SimulcryptService::scrambling`] builds for one service.
#[derive(Debug)]
pub struct Scrambling {
    /// The stage factory (it also gives the PMT hook).
    pub factory: Arc<ScrambleFactory>,
    /// The ECM and EMM PIDs in use, per CA system id.
    pub pids: Vec<(String, u16, Option<u16>)>,
    /// Problems worth a warning (never key material).
    pub warnings: Vec<String>,
}

/// One scrambled service of a multiplex, from [`SimulcryptService::mux_scrambling`].
#[derive(Debug)]
pub struct MuxServiceScrambling {
    /// `service_id`.
    pub service_id: u16,
    /// The hook factory of the multiplexer core.
    pub factory: Arc<MuxServiceScramble>,
    /// Hash of the settings: an unchanged one leaves the running service alone.
    pub fingerprint: u64,
    /// The ECM and EMM PIDs in use, per CA system id.
    pub pids: Vec<(String, u16, Option<u16>)>,
}

/// What [`SimulcryptService::mux_scrambling`] builds for one multiplex.
#[derive(Debug)]
pub struct MuxScrambling {
    /// The scrambled services, in config order.
    pub services: Vec<MuxServiceScrambling>,
    /// CAT and EMMs of the multiplex with the hash of their settings, when a service with
    /// `emm` names a CA system with an EMM generator.
    pub ca: Option<(Arc<MuxCaScramble>, u64)>,
    /// The EMM PIDs of the multiplex, per CA system id.
    pub emm_pids: Vec<(String, u16)>,
    /// Problems worth a warning (never key material).
    pub warnings: Vec<String>,
}

/// Automatic ECM and EMM PIDs from [`AUTO_PID_START`] up, skipping the ones in use.
struct AutoPids {
    used: Vec<u16>,
    next: u16,
}

impl AutoPids {
    fn new(used: Vec<u16>) -> Self {
        Self {
            used,
            next: AUTO_PID_START,
        }
    }

    fn take(&mut self) -> u16 {
        while self.next < AUTO_PID_END && self.used.contains(&self.next) {
            self.next += 1;
        }
        let pid = self.next.min(AUTO_PID_END);
        self.used.push(pid);
        pid
    }
}

/// A stable hash of settings (within one process).
struct Fingerprint(std::hash::DefaultHasher);

impl Fingerprint {
    fn new() -> Self {
        Self(std::hash::DefaultHasher::new())
    }

    fn add<T: Hash + ?Sized>(&mut self, v: &T) {
        v.hash(&mut self.0);
    }

    fn finish(&self) -> u64 {
        self.0.finish()
    }
}

/// Several CA systems share one timeline: the longest `cp_s` of the running ones (10 s when
/// none runs).
fn crypto_period(entries: &BTreeMap<String, Entry>, scramble: &Scramble) -> Duration {
    scramble
        .cas
        .iter()
        .filter_map(|sc| entries.get(&sc.id))
        .map(|e| Duration::from_secs(u64::from(e.config.ecmg.cp_s.max(1))))
        .max()
        .unwrap_or(Duration::from_secs(10))
}

/// See the [module docs](self). Cheap to clone; clones share state.
#[derive(Debug, Clone, Default)]
pub struct SimulcryptService {
    entries: Arc<Mutex<BTreeMap<String, Entry>>>,
    /// The active gate of a hot-standby pair (task 15.12): the ECMG channels connect only
    /// while it is `true`.
    active: Arc<Mutex<Option<tokio::sync::watch::Receiver<bool>>>>,
}

fn ecmg_config(c: &Cas) -> EcmgConfig {
    EcmgConfig {
        host: c.ecmg.host.clone(),
        port: c.ecmg.port,
        channel_id: c.ecmg.channel_id,
        super_cas_id: c.super_cas_id.value(),
        version: c.ecmg.protocol_version,
        timeout: Duration::from_secs(u64::from(c.ecmg.timeout_s.max(1))),
        reconnect_delay: Duration::from_secs(2),
        first_stream_id: c.ecmg.first_stream_id,
    }
}

fn emmg_config(c: &Cas) -> Option<Result<EmmgConfig, String>> {
    let m = c.emmg.as_ref()?;
    Some(
        m.listen
            .parse::<SocketAddr>()
            .map_err(|_| format!("emmg.listen {:?} is not an address", m.listen))
            .map(|listen| EmmgConfig {
                listen,
                udp: m.protocol == EmmgProtocol::Udp,
                allow: m.allow.clone(),
                max_kbps: m.max_kbps,
            }),
    )
}

async fn listen(
    c: &Cas,
    tx: &broadcast::Sender<Arc<EmmBlock>>,
) -> (Option<EmmgServer>, Option<String>) {
    match emmg_config(c) {
        None => (None, None),
        Some(Err(e)) => (None, Some(e)),
        Some(Ok(cfg)) => match EmmgServer::start(cfg, tx.clone()).await {
            Ok(s) => (Some(s), None),
            Err(e) => {
                tracing::warn!(cas = %c.id, error = %e, "cannot listen for the EMMG");
                (None, Some(format!("cannot listen: {e}")))
            }
        },
    }
}

impl SimulcryptService {
    /// A service without CA systems.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Connects the ECMG channels only while `active` is `true` (the active node of a
    /// hot-standby pair, AD-56). Set it before the first [`SimulcryptService::apply`]: the
    /// channels started from then on follow it.
    pub fn set_active(&self, active: tokio::sync::watch::Receiver<bool>) {
        *self.active.lock().unwrap_or_else(PoisonError::into_inner) = Some(active);
    }

    fn active(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Brings the CA systems in line with `cas` (disabled entries are dropped): new ones
    /// connect, changed ones reconnect (their EMMG listener is bound again when its settings
    /// changed), removed ones stop. Streams keep their handles.
    pub async fn apply(&self, cas: &[Cas]) {
        let wanted: Vec<&Cas> = cas.iter().filter(|c| c.enabled).collect();
        let active = self.active();
        let mut rebind = Vec::new();
        {
            let mut entries = self.lock();
            entries.retain(|id, e| {
                let keep = wanted.iter().any(|c| &c.id == id);
                if !keep {
                    e.ecmg.stop();
                }
                keep
            });
            for c in &wanted {
                match entries.get_mut(&c.id) {
                    Some(e) if e.config == **c => {}
                    Some(e) => {
                        e.ecmg.reconfigure(ecmg_config(c));
                        if e.config.emmg != c.emmg {
                            e.emmg = None;
                            rebind.push((*c).clone());
                        }
                        e.config = (*c).clone();
                    }
                    None => {
                        entries.insert(
                            c.id.clone(),
                            Entry {
                                serial: NEXT_SERIAL.fetch_add(1, Ordering::Relaxed),
                                config: (*c).clone(),
                                ecmg: EcmgClient::start_gated(ecmg_config(c), active.clone()),
                                emm_tx: EmmgServer::channel(),
                                emmg: None,
                                emmg_error: None,
                            },
                        );
                        rebind.push((*c).clone());
                    }
                }
            }
        }
        for c in rebind {
            let tx = match self.lock().get(&c.id) {
                Some(e) => e.emm_tx.clone(),
                None => continue,
            };
            let (server, error) = listen(&c, &tx).await;
            if let Some(e) = self.lock().get_mut(&c.id) {
                e.emmg = server;
                e.emmg_error = error;
            }
        }
    }

    /// Whether `id` is a running CA system.
    #[must_use]
    pub fn has(&self, id: &str) -> bool {
        self.lock().contains_key(id)
    }

    /// The scrambling of one service from its `scramble` setting. CA systems that are not
    /// running (disabled or unknown) are left out with a warning; `taken` are output PIDs the
    /// publisher already uses (automatic ECM and EMM PIDs avoid them).
    pub fn scrambling(
        &self,
        scramble: &Scramble,
        taken: &[u16],
        stats: Arc<ScrambleStats>,
    ) -> Scrambling {
        let pair = self.active().is_some();
        let entries = self.lock();
        let mut warnings = Vec::new();
        let mut used: Vec<u16> = taken.to_vec();
        for sc in &scramble.cas {
            used.extend(sc.ecm_pid);
            if scramble.emm
                && let Some(p) = entries
                    .get(&sc.id)
                    .and_then(|e| e.config.emmg.as_ref())
                    .and_then(|m| m.pid)
            {
                used.push(p);
            }
        }
        let mut next_auto = AUTO_PID_START;
        let mut auto = |used: &mut Vec<u16>| {
            while next_auto <= AUTO_PID_END && used.contains(&next_auto) {
                next_auto += 1;
            }
            let pid = next_auto.min(AUTO_PID_END);
            used.push(pid);
            pid
        };
        let mut cas = Vec::new();
        let mut pids = Vec::new();
        for sc in &scramble.cas {
            let Some(e) = entries.get(&sc.id) else {
                warnings.push(format!(
                    "CA system {:?} is not running (disabled or unknown): no ECMs from it",
                    sc.id
                ));
                continue;
            };
            let ecm_pid = sc.ecm_pid.unwrap_or_else(|| auto(&mut used));
            let emm = if scramble.emm {
                e.config.emmg.as_ref().map(|m| {
                    let pid = m.pid.unwrap_or_else(|| auto(&mut used));
                    (
                        pid,
                        hex_bytes(&m.private_data).unwrap_or_default(),
                        m.max_kbps,
                    )
                })
            } else {
                None
            };
            pids.push((sc.id.clone(), ecm_pid, emm.as_ref().map(|x| x.0)));
            cas.push(ScrambleCasSpec {
                id: sc.id.clone(),
                ecmg: e.ecmg.clone(),
                signal: CaSignal {
                    caid: e.config.super_cas_id.ca_system_id(),
                    ecm_pid,
                    ecm_private: hex_bytes(&sc.ecm_private_data).unwrap_or_default(),
                    emm: emm
                        .as_ref()
                        .map(|(pid, private, _)| (*pid, private.clone())),
                },
                access_criteria: hex_bytes(&sc.access_criteria).filter(|a| !a.is_empty()),
                // In a hot-standby pair never clear: the ECMG is connected on the active
                // node only, so `fail: "open"` would send clear on the passive one.
                fail_open: e.config.fail == CasFail::Open && !pair,
                emm: emm.map(|(_, _, kbps)| (e.emm_tx.clone(), kbps)),
            });
        }
        let cp = crypto_period(&entries, scramble);
        let factory = Arc::new(ScrambleFactory::new(
            ScrambleSpec {
                cp,
                pids: scramble.pids,
                cas,
            },
            stats,
        ));
        Scrambling {
            factory,
            pids,
            warnings,
        }
    }

    /// The scrambling of the services of one multiplex. `services` are the scrambled ones in
    /// config order (`service_id`, its `scramble`, its counters); `taken` are output PIDs the
    /// multiplex uses otherwise. ECM PIDs come from the config or, one per service and CA
    /// system, from 0x1F00 up without clashing with each other, with `taken` or with explicit
    /// PIDs. EMMs go once per multiplex: every CA system with an EMM generator that a service
    /// with `emm` names gets one EMM PID and one CA descriptor in the CAT, counted in
    /// `emm_stats`.
    pub fn mux_scrambling(
        &self,
        services: &[(u16, &Scramble, Arc<ScrambleStats>)],
        taken: &[u16],
        emm_stats: Arc<ScrambleStats>,
    ) -> MuxScrambling {
        let pair = self.active().is_some();
        let entries = self.lock();
        let mut used: Vec<u16> = taken.to_vec();
        let mut emm_ids: Vec<&str> = Vec::new();
        for (_, scramble, _) in services {
            for sc in &scramble.cas {
                used.extend(sc.ecm_pid);
                if scramble.emm
                    && let Some(m) = entries.get(&sc.id).and_then(|e| e.config.emmg.as_ref())
                {
                    used.extend(m.pid);
                    if !emm_ids.contains(&sc.id.as_str()) {
                        emm_ids.push(&sc.id);
                    }
                }
            }
        }
        let mut alloc = AutoPids::new(used);
        let mut warnings = Vec::new();
        let mut emm = Vec::new();
        for id in &emm_ids {
            let Some(e) = entries.get(*id) else { continue };
            let Some(m) = e.config.emmg.as_ref() else {
                continue;
            };
            let pid = m.pid.unwrap_or_else(|| alloc.take());
            emm.push(MuxEmmCas {
                id: (*id).to_owned(),
                signal: CaSignal {
                    caid: e.config.super_cas_id.ca_system_id(),
                    ecm_pid: 0,
                    ecm_private: Vec::new(),
                    emm: Some((pid, hex_bytes(&m.private_data).unwrap_or_default())),
                },
                tx: e.emm_tx.clone(),
                max_kbps: m.max_kbps,
            });
        }
        let emm_pid = |id: &str| {
            emm.iter()
                .find(|c| c.id == id)
                .and_then(|c| c.signal.emm.as_ref())
                .map(|e| e.0)
        };
        let mut out = Vec::new();
        for (service_id, scramble, stats) in services {
            let mut cas = Vec::new();
            let mut pids = Vec::new();
            let mut fp = Fingerprint::new();
            fp.add(service_id);
            fp.add(&format!("{scramble:?}"));
            for sc in &scramble.cas {
                let Some(e) = entries.get(&sc.id) else {
                    warnings.push(format!(
                        "service {service_id}: CA system {:?} is not running (disabled or \
                         unknown): no ECMs from it",
                        sc.id
                    ));
                    continue;
                };
                let ecm_pid = sc.ecm_pid.unwrap_or_else(|| alloc.take());
                pids.push((
                    sc.id.clone(),
                    ecm_pid,
                    if scramble.emm { emm_pid(&sc.id) } else { None },
                ));
                fp.add(&(
                    &sc.id,
                    e.serial,
                    ecm_pid,
                    e.config.super_cas_id.value(),
                    e.config.fail == CasFail::Open,
                    e.config.ecmg.cp_s,
                ));
                cas.push(ScrambleCasSpec {
                    id: sc.id.clone(),
                    ecmg: e.ecmg.clone(),
                    signal: CaSignal {
                        caid: e.config.super_cas_id.ca_system_id(),
                        ecm_pid,
                        ecm_private: hex_bytes(&sc.ecm_private_data).unwrap_or_default(),
                        emm: None,
                    },
                    access_criteria: hex_bytes(&sc.access_criteria).filter(|a| !a.is_empty()),
                    fail_open: e.config.fail == CasFail::Open && !pair,
                    emm: None,
                });
            }
            let cp = crypto_period(&entries, scramble);
            out.push(MuxServiceScrambling {
                service_id: *service_id,
                factory: Arc::new(MuxServiceScramble::new(
                    ScrambleSpec {
                        cp,
                        pids: scramble.pids,
                        cas,
                    },
                    Arc::clone(stats),
                )),
                fingerprint: fp.finish(),
                pids,
            });
        }
        let ca = (!emm.is_empty()).then(|| {
            let mut fp = Fingerprint::new();
            for c in &emm {
                let serial = entries.get(&c.id).map_or(0, |e| e.serial);
                fp.add(&(&c.id, serial, &c.signal, c.max_kbps));
            }
            let pids = emm
                .iter()
                .filter_map(|c| Some((c.id.clone(), c.signal.emm.as_ref()?.0)))
                .collect();
            (
                Arc::new(MuxCaScramble::new(emm, emm_stats)),
                fp.finish(),
                pids,
            )
        });
        let (ca, emm_pids) = match ca {
            Some((f, fp, pids)) => (Some((f, fp)), pids),
            None => (None, Vec::new()),
        };
        MuxScrambling {
            services: out,
            ca,
            emm_pids,
            warnings,
        }
    }

    /// The state of every running CA system, in id order.
    #[must_use]
    pub fn status(&self) -> Vec<CasStatus> {
        self.lock()
            .iter()
            .map(|(id, e)| {
                let stats: Option<&EmmgStats> = e.emmg.as_ref().map(EmmgServer::stats);
                let es = e.ecmg.stats();
                let lat = &es.latency;
                CasStatus {
                    ecm_streams: e.ecmg.stream_count() as u64,
                    connects: es.connects.get(),
                    failures: es.failures.get(),
                    stream_errors: es.stream_errors.get(),
                    latency_last_us: (lat.count.get() > 0).then(|| lat.last_us.get()),
                    latency_sum_us: lat.sum_us.get(),
                    latency_count: lat.count.get(),
                    latency_buckets: std::array::from_fn(|i| {
                        lat.buckets
                            .get(i)
                            .map_or(0, gammity_core::stats::Counter::get)
                    }),
                    emmg_clients: e.emmg.as_ref().map(EmmgServer::clients).unwrap_or_default(),
                    emmg_connections: stats.map_or(0, |s| s.connections.get()),
                    emmg_refused: stats.map_or(0, |s| s.refused.get()),
                    emm_datagrams: stats.map_or(0, |s| s.datagrams.get()),
                    emm_dropped: stats.map_or(0, |s| s.dropped.get()),
                    id: id.clone(),
                    ecmg: e.ecmg.link(),
                    ecms: e.ecmg.stats().ecms.get(),
                    provisions: e.ecmg.stats().provisions.get(),
                    emmg: match (&e.emmg, &e.emmg_error) {
                        (Some(s), _) => Some(Ok(s.local_addr())),
                        (None, Some(err)) => Some(Err(err.clone())),
                        (None, None) => None,
                    },
                    emmg_channels: stats.map_or(0, |s| s.channels.get()),
                    emm_bytes: stats.map_or(0, |s| s.bytes.get()),
                }
            })
            .collect()
    }

    /// Stops every CA system.
    pub fn stop(&self) {
        let mut entries = self.lock();
        for e in entries.values() {
            e.ecmg.stop();
        }
        entries.clear();
    }
}
