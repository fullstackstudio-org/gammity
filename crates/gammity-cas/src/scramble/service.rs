//! [`SimulcryptService`]: the process-wide side of Simulcrypt. One [`EcmgClient`] per enabled
//! `cas[]` entry and, for entries with `emmg`, one [`EmmgServer`] whose EMMs go out on a
//! broadcast channel that outlives listener restarts. Streams with `scramble` get their
//! [`ScrambleFactory`] from [`SimulcryptService::scrambling`]; a changed `cas[]` entry only
//! reconnects its channel and rebinds its listener ([`SimulcryptService::apply`]), the streams
//! keep running and extend their crypto period meanwhile.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use gammity_config::model::{Cas, CasFail, EmmgProtocol, Scramble, hex_bytes};
use tokio::sync::broadcast;

use super::psi::CaSignal;
use super::stage::{ScrambleCasSpec, ScrambleFactory, ScrambleSpec, ScrambleStats};
use crate::simulcrypt::{
    EcmgClient, EcmgConfig, EcmgLink, EmmBlock, EmmgConfig, EmmgServer, EmmgStats,
};

/// First PID of the range automatic ECM and EMM PIDs come from (MUX-AD-6).
pub const AUTO_PID_START: u16 = 0x1F00;
/// Last PID of that range.
pub const AUTO_PID_END: u16 = 0x1FFE;

#[derive(Debug)]
struct Entry {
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

/// See the [module docs](self). Cheap to clone; clones share state.
#[derive(Debug, Clone, Default)]
pub struct SimulcryptService {
    entries: Arc<Mutex<BTreeMap<String, Entry>>>,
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

    /// Brings the CA systems in line with `cas` (disabled entries are dropped): new ones
    /// connect, changed ones reconnect (their EMMG listener is bound again when its settings
    /// changed), removed ones stop. Streams keep their handles.
    pub async fn apply(&self, cas: &[Cas]) {
        let wanted: Vec<&Cas> = cas.iter().filter(|c| c.enabled).collect();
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
                                config: (*c).clone(),
                                ecmg: EcmgClient::start(ecmg_config(c)),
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
        let mut cp = Duration::from_secs(10);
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
                fail_open: e.config.fail == CasFail::Open,
                emm: emm.map(|(_, _, kbps)| (e.emm_tx.clone(), kbps)),
            });
        }
        // Several CA systems share one timeline; take the longest crypto period asked for.
        for sc in &scramble.cas {
            if let Some(e) = entries.get(&sc.id) {
                cp = cp.max(Duration::from_secs(u64::from(e.config.ecmg.cp_s.max(1))));
            }
        }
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

    /// The state of every running CA system, in id order.
    #[must_use]
    pub fn status(&self) -> Vec<CasStatus> {
        self.lock()
            .iter()
            .map(|(id, e)| {
                let stats: Option<&EmmgStats> = e.emmg.as_ref().map(EmmgServer::stats);
                CasStatus {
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
