//! Conditional access in the API (tasks 8.7 and 8.13): [`CasHub`] turns what the engine
//! publishes in its [`CasRegistry`] (the descrambling handles of every stream, the Simulcrypt
//! scrambling of streams and multiplex services, the softcam service and the Simulcrypt
//! service) into the DTOs of `GET /softcams`, `GET /cas`, the `descramble` and `scramble`
//! blocks of the stream status, the `scramble` block of multiplex services, the `ca` badge of
//! the stream rows and the WebSocket topic `cas`.
//!
//! The hub task samples once per second: it keeps a minute of ECM response times per softcam,
//! the EMM bitrate per CA system and EMM generator, and turns changes of the counters into
//! `stream.event`s (`bad_key`, `cw_timeout`, `cam_down`, `ecmg_down`,
//! `cp_extended`). Everything else is computed on request.
//!
//! Only counters, states, PIDs and CAIDs leave this module; keys, control words, ECM and EMM
//! content, passwords and DES keys never do (CAS-AD-10): none of the types read here holds
//! them.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gammity_cas::cam::{EcmFailure, SoftcamSnapshot};
use gammity_cas::newcamd::CamState;
use gammity_cas::scramble::CasStatus;
use gammity_cas::simulcrypt::EcmgLink;
use gammity_cas::{
    CasRegistry, DescrambleMode, DescrambleSnapshot, DescrambleState, InputCas, KeyStatus,
    StreamScramble,
};
use gammity_config::ConfigStore;
use gammity_config::model::{
    CasFail, Config, DescrambleSource, EmmgProtocol, Scramble, SoftcamType,
};
use gammity_core::{StreamEvent, StreamEventKind, StreamEvents};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::dto::{
    CaBadge, CamFailoverInfo, CasSnapshot, CasSystemInfo, CasUser, DescrambleEcmInfo,
    DescrambleInfo, DescrambleModeInfo, DescrambleSourceInfo, DescrambleStateInfo, EcmFailureInfo,
    EcmgChannelInfo, EcmgInfo, EcmgStateInfo, EmmgClientDto, EmmgInfo, KeyStateInfo,
    ScrambleCasInfo, ScrambleInfo, ScrambleStateInfo, SoftcamEcmStats, SoftcamInfo, SoftcamState,
    SoftcamUser, StreamEventInfo,
};

/// Seconds of ECM response times kept per softcam.
pub const ECM_HISTORY: usize = 60;
/// Capacity of the event relay.
const RELAY_CAPACITY: usize = 256;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn mode_info(mode: DescrambleMode) -> DescrambleModeInfo {
    match mode {
        DescrambleMode::Biss => DescrambleModeInfo::Biss,
        DescrambleMode::BissE => DescrambleModeInfo::BissE,
        DescrambleMode::Cam => DescrambleModeInfo::Cam,
        DescrambleMode::Ci => DescrambleModeInfo::Ci,
    }
}

fn state_info(state: DescrambleState) -> DescrambleStateInfo {
    match state {
        DescrambleState::Off => DescrambleStateInfo::Off,
        DescrambleState::WaitingKey => DescrambleStateInfo::WaitingKey,
        DescrambleState::Descrambling => DescrambleStateInfo::Descrambling,
        DescrambleState::BadKey => DescrambleStateInfo::BadKey,
        DescrambleState::NotSupported => DescrambleStateInfo::NotSupported,
        DescrambleState::CiLimit => DescrambleStateInfo::CiLimit,
    }
}

fn key_info(key: KeyStatus) -> KeyStateInfo {
    match key {
        KeyStatus::Missing => KeyStateInfo::Missing,
        KeyStatus::Unverified => KeyStateInfo::Unverified,
        KeyStatus::Provisional => KeyStateInfo::Provisional,
        KeyStatus::Verified => KeyStateInfo::Verified,
        KeyStatus::Bad => KeyStateInfo::Bad,
    }
}

fn softcam_state(state: Option<CamState>, enabled: bool) -> SoftcamState {
    if !enabled {
        return SoftcamState::Disabled;
    }
    match state {
        Some(CamState::Connected) => SoftcamState::Connected,
        Some(CamState::LoginFailed) => SoftcamState::LoginFailed,
        Some(CamState::Down) => SoftcamState::Down,
        Some(CamState::Connecting) | None => SoftcamState::Connecting,
    }
}

fn failure_info(f: EcmFailure) -> EcmFailureInfo {
    match f {
        EcmFailure::NotFound => EcmFailureInfo::NotFound,
        EcmFailure::Timeout => EcmFailureInfo::Timeout,
        EcmFailure::ConnectionLost => EcmFailureInfo::ConnectionLost,
        EcmFailure::Rejected => EcmFailureInfo::Rejected,
        EcmFailure::NoSoftcam => EcmFailureInfo::NoSoftcam,
    }
}

/// The API form of one input's descrambling. `before`/`after`: the raw input and the
/// outgoing stream carry scrambled packets.
#[must_use]
pub fn descramble_info(input: &InputCas, before: bool, after: bool) -> DescrambleInfo {
    let s: DescrambleSnapshot = input.stats.snapshot();
    let cam = input.cam.as_ref().map(|c| c.snapshot());
    DescrambleInfo {
        mode: mode_info(input.mode),
        hardware_verified: input.mode.hardware_verified(),
        state: state_info(s.state),
        key: key_info(s.key),
        scrambled_before: before,
        scrambled_after: after,
        scrambled_packets: s.scrambled_in,
        descrambled_packets: s.descrambled,
        missing_key_packets: s.undescrambled,
        dropped_packets: s.dropped,
        bad_key: s.bad_key,
        cw_changes: s.cw_changes,
        provisional_keys: s.provisional,
        ecm_sections: s.ecm_sections,
        last_cw_change_ms: s.last_cw_change_ms,
        ecm_pid: cam.as_ref().and_then(|c| c.ecm_pid),
        caid: cam.as_ref().and_then(|c| c.caid),
        active_cam: cam.as_ref().and_then(|c| c.active_cam.clone()),
        cams: input.cams.clone(),
        parallel: cam.as_ref().is_some_and(|c| c.parallel),
        failover: cam.as_ref().and_then(|c| {
            c.failover.as_ref().map(|f| CamFailoverInfo {
                since_ms: f.since_ms,
                primary: f.primary.clone(),
                reason: failure_info(f.reason),
            })
        }),
        source: match &input.source {
            DescrambleSource::Input => DescrambleSourceInfo::Input,
            DescrambleSource::Adapter(_) => DescrambleSourceInfo::Adapter,
            DescrambleSource::Global => DescrambleSourceInfo::Global,
        },
        inherited_from: match &input.source {
            DescrambleSource::Adapter(id) => Some(id.clone()),
            _ => None,
        },
        ecm: cam.map(|c| DescrambleEcmInfo {
            requests: c.requests,
            deduped: c.deduped,
            suppressed: c.suppressed,
            busy: c.busy,
            failure: c.failure.map(failure_info),
            ok: c.ok,
            empty: c.empty,
            timeouts: c.timeouts,
            leg_timeouts: c.leg_timeouts,
            failed: c.failed,
            no_cam: c.no_cam,
            cache_hits: c.cache_hits,
            joined: c.joined,
            skipped: c.skipped,
            cam_switches: c.cam_switches,
            last_ms: c.last_ms,
        }),
    }
}

/// The `ca` badge of a stream row: `active` is the descrambling of the input on air (if it
/// descrambles), `in_scrambled` whether that input carries scrambled packets, `out_scrambled`
/// whether the outgoing stream does.
#[must_use]
pub fn badge(active: Option<&InputCas>, in_scrambled: bool, out_scrambled: bool) -> CaBadge {
    if out_scrambled {
        return CaBadge::ScrambledOut;
    }
    if !in_scrambled {
        return CaBadge::Clear;
    }
    match active.map(|i| i.stats.state()) {
        None | Some(DescrambleState::Off) => CaBadge::Clear,
        Some(DescrambleState::Descrambling) => CaBadge::Descrambled,
        Some(_) => CaBadge::KeyProblem,
    }
}

fn ecmg_state(link: &EcmgLink) -> EcmgStateInfo {
    match link {
        EcmgLink::Connecting => EcmgStateInfo::Connecting,
        EcmgLink::Open(_) => EcmgStateInfo::Open,
        EcmgLink::Down(_) => EcmgStateInfo::Down,
        EcmgLink::Stopped => EcmgStateInfo::Stopped,
        EcmgLink::Standby => EcmgStateInfo::Standby,
    }
}

fn fail_word(f: CasFail) -> String {
    match f {
        CasFail::Closed => "closed",
        CasFail::Open => "open",
    }
    .to_owned()
}

fn scramble_state(s: &StreamScramble) -> ScrambleStateInfo {
    if s.stats.no_ecm.get() == 0 {
        ScrambleStateInfo::Scrambling
    } else if s.stats.clear.get() == 1 {
        ScrambleStateInfo::Clear
    } else {
        ScrambleStateInfo::FailClosed
    }
}

/// The API form of the Simulcrypt scrambling of a stream or service (`scramble` is its
/// config, for the nominal crypto period).
#[must_use]
pub fn scramble_info(
    s: &StreamScramble,
    scramble: Option<&Scramble>,
    config: &Config,
    status: &[CasStatus],
) -> ScrambleInfo {
    let st = &s.stats;
    let cp_s = scramble
        .into_iter()
        .flat_map(|sc| sc.cas.iter())
        .filter_map(|c| config.cas_system(&c.id))
        .filter(|c| c.enabled)
        .map(|c| c.ecmg.cp_s)
        .max()
        .unwrap_or(10);
    let last = st.last_cp_ms.get();
    ScrambleInfo {
        state: scramble_state(s),
        ecm_on_air: st.no_ecm.get() == 0,
        cp_number: st.cp.get(),
        cp_s,
        cp_extended: st.extended.get(),
        last_cp_change_ms: (last > 0).then_some(last),
        ecms: st.ecms.get(),
        provisions: st.provisions.get(),
        scrambled_packets: st.scrambled.get(),
        ecm_packets: st.ecm_packets.get(),
        emm_packets: st.emm_packets.get(),
        emm_dropped: st.emm_dropped.get(),
        cas: s
            .cas
            .iter()
            .map(|(id, ecm_pid, emm_pid)| ScrambleCasInfo {
                id: id.clone(),
                ecm_pid: *ecm_pid,
                emm_pid: *emm_pid,
                ecmg: status
                    .iter()
                    .find(|c| &c.id == id)
                    .map_or(EcmgStateInfo::Stopped, |c| ecmg_state(&c.ecmg)),
                fail: config
                    .cas_system(id)
                    .map_or_else(|| fail_word(CasFail::Closed), |c| fail_word(c.fail)),
            })
            .collect(),
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct InputMarks {
    bad_key: u64,
    timeouts: u64,
}

#[derive(Debug, Default)]
struct HubState {
    /// Per softcam: ECM response time per second (0: no answer that second).
    history: HashMap<String, VecDeque<u32>>,
    /// Per softcam: answers counted at the previous sample.
    answers: HashMap<String, u64>,
    /// Per softcam: connected at the previous sample.
    connected: HashMap<String, bool>,
    /// Per (stream, input): counters at the previous sample.
    inputs: HashMap<(String, String), InputMarks>,
    /// Per CA system: EMM bytes at the previous sample and the bitrate since, kbit/s.
    emm: HashMap<String, (u64, f64)>,
    /// Per (CA system, client id): the same for each EMM generator.
    emm_clients: HashMap<(String, u32), (u64, f64)>,
    /// Per CA system: its ECMG channel was open at the previous sample.
    ecmg_open: HashMap<String, bool>,
    /// Per scrambled (publisher, service): extended crypto periods at the previous sample.
    extended: HashMap<(String, Option<u16>), u64>,
    /// The latest descrambling events of all streams, oldest first.
    events: VecDeque<Arc<StreamEventInfo>>,
}

/// Descrambling events kept for `GET /streams/{id}/ecm`.
const EVENT_HISTORY: usize = 256;

struct Inner {
    registry: CasRegistry,
    config: ConfigStore,
    state: Mutex<HubState>,
    relay: broadcast::Sender<Arc<StreamEventInfo>>,
}

/// See the [module documentation](self). Cheap to clone.
#[derive(Clone)]
pub struct CasHub {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for CasHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CasHub").finish_non_exhaustive()
    }
}

impl CasHub {
    /// A hub over `registry`; nothing runs until [`CasHub::spawn`].
    #[must_use]
    pub fn new(registry: CasRegistry, config: ConfigStore) -> Self {
        let (relay, _) = broadcast::channel(RELAY_CAPACITY);
        Self {
            inner: Arc::new(Inner {
                registry,
                config,
                state: Mutex::new(HubState::default()),
                relay,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, HubState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The registry the engine publishes in.
    #[must_use]
    pub fn registry(&self) -> &CasRegistry {
        &self.inner.registry
    }

    /// The descrambling inputs of `stream`.
    #[must_use]
    pub fn stream(&self, stream: &str) -> Option<Arc<[InputCas]>> {
        self.inner.registry.stream(stream)
    }

    /// Descramble events (`stream.event` with the kinds of this module).
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<StreamEventInfo>> {
        self.inner.relay.subscribe()
    }

    /// Drops the connection(s) of softcam `id` and connects again. `false` when there is no
    /// softcam service or no such softcam.
    #[must_use]
    pub fn reconnect(&self, id: &str) -> bool {
        let config = self.inner.config.config();
        if !config.softcam.iter().any(|s| s.id == id && s.enabled) {
            return false;
        }
        match self.inner.registry.service() {
            Some(service) => {
                service.reconnect(id);
                true
            }
            None => false,
        }
    }

    /// Whether softcam `id` is in the config.
    #[must_use]
    pub fn exists(&self, id: &str) -> bool {
        self.inner
            .config
            .config()
            .softcam
            .iter()
            .any(|s| s.id == id)
    }

    /// Every configured softcam with its state, in id order.
    #[must_use]
    pub fn softcams(&self) -> Vec<SoftcamInfo> {
        let config = self.inner.config.config();
        let live: HashMap<String, SoftcamSnapshot> = self
            .inner
            .registry
            .service()
            .map(|s| s.softcams())
            .unwrap_or_default()
            .into_iter()
            .map(|s| (s.id.clone(), s))
            .collect();
        let streams = self.inner.registry.all();
        let history = {
            let state = self.state();
            state.history.clone()
        };
        let mut list: Vec<SoftcamInfo> = config
            .softcam
            .iter()
            .map(|cfg| {
                let snap = live.get(&cfg.id);
                let users = streams
                    .iter()
                    .flat_map(|(stream, inputs)| {
                        inputs.iter().filter_map(move |i| {
                            let rank = i.cams.iter().position(|c| *c == cfg.id)?;
                            let active_cam = i.cam.as_ref().and_then(|c| c.snapshot().active_cam);
                            let active_rank = active_cam
                                .as_ref()
                                .and_then(|a| i.cams.iter().position(|c| c == a));
                            Some(SoftcamUser {
                                stream: stream.clone(),
                                input: i.input.clone(),
                                rank: u32::try_from(rank).unwrap_or(u32::MAX),
                                active: active_cam.as_deref() == Some(cfg.id.as_str()),
                                failed_over: active_rank.is_some_and(|a| a > rank),
                            })
                        })
                    })
                    .collect();
                let stats = snap.map(|s| s.stats).unwrap_or_default();
                SoftcamInfo {
                    id: cfg.id.clone(),
                    name: cfg.name.clone(),
                    enabled: cfg.enabled,
                    kind: match cfg.kind {
                        SoftcamType::Newcamd => "newcamd".to_owned(),
                    },
                    host: cfg.host.clone(),
                    port: cfg.port,
                    state: softcam_state(snap.and_then(|s| s.state), cfg.enabled),
                    connections: snap.map_or(0, |s| u32::try_from(s.connections).unwrap_or(0)),
                    split_cam: cfg.split_cam,
                    caid: snap.and_then(|s| s.caid),
                    providers: snap.map(|s| s.providers.clone()).unwrap_or_default(),
                    connects: stats.connects,
                    ecm: SoftcamEcmStats {
                        requests: stats.ecm_requests,
                        ok: stats.ecm_ok,
                        empty: stats.ecm_empty,
                        timeouts: stats.ecm_timeouts,
                        deduped: snap.map_or(0, |s| s.ecm_deduped),
                        suppressed: snap.map_or(0, |s| s.ecm_suppressed),
                        capped: stats.ecm_capped,
                        last_ms: stats.last_ms,
                        avg_ms: stats.avg_ms,
                        p95_ms: stats.p95_ms,
                    },
                    emm_sent: stats.emm_sent,
                    ecm_ms_history: history
                        .get(&cfg.id)
                        .map(|h| h.iter().copied().collect())
                        .unwrap_or_default(),
                    users,
                    last_error: snap.and_then(|s| s.last_error.clone()),
                }
            })
            .collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list
    }

    /// The `cas.snapshot` / `cas.update` payload.
    #[must_use]
    pub fn snapshot(&self) -> CasSnapshot {
        CasSnapshot {
            time_ms: now_ms(),
            softcams: self.softcams(),
            systems: self.systems(),
        }
    }

    fn cas_status(&self) -> Vec<CasStatus> {
        self.inner
            .registry
            .simulcrypt()
            .map(|s| s.status())
            .unwrap_or_default()
    }

    /// The `scramble` block of stream `id`, when it scrambles with Simulcrypt.
    #[must_use]
    pub fn stream_scramble(&self, id: &str) -> Option<ScrambleInfo> {
        let s = self.inner.registry.scramble(id)?;
        // The effective config: the parts of a stream that is transcoded inline carry the
        // stream's `scramble` there, not in the file (AD-75).
        let config = self.inner.config.effective();
        let scramble = config.stream(id).and_then(|c| c.scramble.as_ref());
        Some(scramble_info(&s, scramble, &config, &self.cas_status()))
    }

    /// The `scramble` blocks of the scrambled services of multiplex `id`, by `service_id`.
    #[must_use]
    pub fn mux_scrambles(&self, id: &str) -> HashMap<u16, ScrambleInfo> {
        let Some(m) = self.inner.registry.mux_scramble(id) else {
            return HashMap::new();
        };
        let config = self.inner.config.config();
        let status = self.cas_status();
        let mux = config.multiplex(id);
        m.services
            .iter()
            .map(|(service_id, s)| {
                let scramble = mux
                    .and_then(|m| m.services.iter().find(|x| x.service_id == *service_id))
                    .and_then(|x| x.scramble.as_ref());
                (*service_id, scramble_info(s, scramble, &config, &status))
            })
            .collect()
    }

    /// Every scrambled stream and multiplex service: `(publisher, service_id, scrambling)`.
    fn scrambled(&self) -> Vec<(String, Option<u16>, StreamScramble)> {
        let reg = &self.inner.registry;
        let mut out: Vec<(String, Option<u16>, StreamScramble)> = reg
            .scrambled_streams()
            .into_iter()
            .filter_map(|id| {
                let s = reg.scramble(&id)?;
                Some((id, None, s))
            })
            .collect();
        for (mux, m) in reg.mux_scrambles() {
            for (service_id, s) in m.services {
                out.push((mux.clone(), Some(service_id), s));
            }
        }
        out
    }

    /// Every configured CA system with its ECMG channel, EMMG listener and users, in id order.
    #[must_use]
    pub fn systems(&self) -> Vec<CasSystemInfo> {
        let config = self.inner.config.config();
        let status = self.cas_status();
        let scrambled = self.scrambled();
        let (emm, clients) = {
            let state = self.state();
            (state.emm.clone(), state.emm_clients.clone())
        };
        // A part of a stream that is transcoded inline scrambles for the stream (AD-75).
        let facade = crate::inline_facade::Facade::new(self.inner.config.effective_state());
        let mut list: Vec<CasSystemInfo> = config
            .cas
            .iter()
            .map(|cfg| {
                let live = status.iter().find(|s| s.id == cfg.id);
                let users: Vec<(CasUser, u64)> = scrambled
                    .iter()
                    .filter_map(|(publisher, service_id, s)| {
                        let (_, ecm_pid, _) = s.cas.iter().find(|(id, _, _)| *id == cfg.id)?;
                        Some((
                            CasUser {
                                publisher: facade.parent_or_self(publisher).to_owned(),
                                service_id: *service_id,
                                ecm_pid: *ecm_pid,
                                state: scramble_state(s),
                                cp_number: s.stats.cp.get(),
                            },
                            s.stats.extended.get(),
                        ))
                    })
                    .collect();
                let channel = match live.map(|l| &l.ecmg) {
                    Some(EcmgLink::Open(c)) => Some(EcmgChannelInfo {
                        delay_start_ms: i32::from(c.delay_start),
                        delay_stop_ms: i32::from(c.delay_stop),
                        ecm_rep_period_ms: u32::from(c.ecm_rep_period),
                        min_cp_ms: u32::try_from(c.min_cp().as_millis()).unwrap_or(u32::MAX),
                        max_streams: c.max_streams,
                        lead_cw: c.lead_cw,
                        cw_per_msg: c.cw_per_msg,
                        max_comp_time_ms: u32::from(c.max_comp_time),
                        ts_packets: c.ts_packets,
                    }),
                    _ => None,
                };
                #[allow(clippy::cast_precision_loss)]
                let ms = |us: u64| us as f64 / 1000.0;
                let ecmg = EcmgInfo {
                    host: cfg.ecmg.host.clone(),
                    port: cfg.ecmg.port,
                    channel_id: cfg.ecmg.channel_id,
                    protocol_version: cfg.ecmg.protocol_version,
                    cp_s: cfg.ecmg.cp_s,
                    state: live.map_or(EcmgStateInfo::Stopped, |l| ecmg_state(&l.ecmg)),
                    channel,
                    ecm_streams: live.map_or(0, |l| l.ecm_streams),
                    connects: live.map_or(0, |l| l.connects),
                    failures: live.map_or(0, |l| l.failures),
                    stream_errors: live.map_or(0, |l| l.stream_errors),
                    provisions: live.map_or(0, |l| l.provisions),
                    ecms: live.map_or(0, |l| l.ecms),
                    ecm_latency_ms: live.and_then(|l| l.latency_last_us).map(ms),
                    ecm_latency_avg_ms: live
                        .filter(|l| l.latency_count > 0)
                        .map(|l| ms(l.latency_sum_us / l.latency_count)),
                    last_error: match live.map(|l| &l.ecmg) {
                        Some(EcmgLink::Down(why)) => Some(why.clone()),
                        _ => None,
                    },
                };
                let emmg = cfg.emmg.as_ref().map(|m| EmmgInfo {
                    listen: m.listen.clone(),
                    protocol: match m.protocol {
                        EmmgProtocol::Tcp => "tcp",
                        EmmgProtocol::Udp => "udp",
                    }
                    .to_owned(),
                    listening: live.is_some_and(|l| matches!(l.emmg, Some(Ok(_)))),
                    error: live.and_then(|l| match &l.emmg {
                        Some(Err(e)) => Some(e.clone()),
                        _ => None,
                    }),
                    max_kbps: m.max_kbps,
                    pid: m.pid,
                    channels: live.map_or(0, |l| l.emmg_channels),
                    connections: live.map_or(0, |l| l.emmg_connections),
                    refused: live.map_or(0, |l| l.emmg_refused),
                    datagrams: live.map_or(0, |l| l.emm_datagrams),
                    dropped: live.map_or(0, |l| l.emm_dropped),
                    bytes: live.map_or(0, |l| l.emm_bytes),
                    kbps: emm.get(&cfg.id).map_or(0.0, |e| e.1),
                    clients: live
                        .map(|l| {
                            l.emmg_clients
                                .iter()
                                .map(|c| EmmgClientDto {
                                    client_id: c.client_id,
                                    peer: c.peer.to_string(),
                                    since_ms: c.since_ms,
                                    streams: c.streams,
                                    granted_kbps: c.granted_kbps,
                                    kbps: clients
                                        .get(&(cfg.id.clone(), c.client_id))
                                        .map_or(0.0, |e| e.1),
                                    datagrams: c.datagrams,
                                    bytes: c.bytes,
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                });
                CasSystemInfo {
                    id: cfg.id.clone(),
                    name: cfg.name.clone(),
                    enabled: cfg.enabled,
                    super_cas_id: format!("{:08X}", cfg.super_cas_id.value()),
                    caid: cfg.super_cas_id.ca_system_id(),
                    fail: fail_word(cfg.fail),
                    ecmg,
                    emmg,
                    cp_extended: users.iter().map(|(_, e)| e).sum(),
                    users: users.into_iter().map(|(u, _)| u).collect(),
                }
            })
            .collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list
    }

    /// Runs the sampling task until `cancel`. The softcam events of the stream event bus
    /// `events` (`softcam_failover`, `softcam_recovered`, raised by the softcam service) are
    /// kept with the descrambling events for `GET /streams/{id}/ecm`.
    pub fn spawn(&self, events: &StreamEvents, cancel: CancellationToken) {
        let hub = self.clone();
        let mut bus = events.subscribe();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut open = true;
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    _ = tick.tick() => hub.sample(),
                    e = bus.recv(), if open => match e {
                        Ok(e) => hub.keep_softcam_event(&e),
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => open = false,
                    },
                }
            }
        });
    }

    /// Keeps a softcam event of the stream event bus in the event history. It is not relayed
    /// again: the stream event bus reaches the clients itself.
    fn keep_softcam_event(&self, e: &StreamEvent) {
        if !matches!(
            e.kind,
            StreamEventKind::SoftcamFailover | StreamEventKind::SoftcamRecovered
        ) {
            return;
        }
        let mut state = self.state();
        if state.events.len() >= EVENT_HISTORY {
            state.events.pop_front();
        }
        state
            .events
            .push_back(Arc::new(crate::convert::stream_event(e)));
    }

    /// The latest descrambling events of `stream` (`bad_key`, `cw_timeout`, `cam_down`,
    /// `softcam_failover`, `softcam_recovered`, `ecmg_down`, `cp_extended`), oldest first, at
    /// most `limit`.
    #[must_use]
    pub fn recent_events(&self, stream: &str, limit: usize) -> Vec<StreamEventInfo> {
        let state = self.state();
        let mut list: Vec<StreamEventInfo> = state
            .events
            .iter()
            .rev()
            .filter(|e| e.stream == stream)
            .take(limit)
            .map(|e| (**e).clone())
            .collect();
        list.reverse();
        list
    }

    fn event(&self, stream: &str, kind: &str, input: &str, from: Option<String>, reason: String) {
        let event = Arc::new(StreamEventInfo {
            stream: stream.to_owned(),
            part: None,
            kind: kind.to_owned(),
            input: (!input.is_empty()).then(|| input.to_owned()),
            from,
            reason,
            at_ms: now_ms(),
            scte35: None,
            switch: None,
        });
        {
            let mut state = self.state();
            if state.events.len() >= EVENT_HISTORY {
                state.events.pop_front();
            }
            state.events.push_back(Arc::clone(&event));
        }
        let _ = self.inner.relay.send(event);
    }

    /// One sample of the Simulcrypt side: EMM bitrates, and `ecmg_down` / `cp_extended`
    /// events for the streams and services that use a CA system.
    fn sample_simulcrypt(&self) {
        let status = self.cas_status();
        let scrambled = self.scrambled();
        let mut events: Vec<(String, &'static str, String)> = Vec::new();
        {
            let mut guard = self.state();
            let state = &mut *guard;
            let rate = |prev: Option<(u64, f64)>, bytes: u64| {
                #[allow(clippy::cast_precision_loss)]
                prev.map_or(0.0, |(b, _)| bytes.saturating_sub(b) as f64 * 8.0 / 1000.0)
            };
            let mut seen_clients = Vec::new();
            for c in &status {
                let prev = state.emm.get(&c.id).copied();
                state
                    .emm
                    .insert(c.id.clone(), (c.emm_bytes, rate(prev, c.emm_bytes)));
                for cl in &c.emmg_clients {
                    let key = (c.id.clone(), cl.client_id);
                    let prev = state.emm_clients.get(&key).copied();
                    state
                        .emm_clients
                        .insert(key.clone(), (cl.bytes, rate(prev, cl.bytes)));
                    seen_clients.push(key);
                }
                let open = matches!(c.ecmg, EcmgLink::Open(_));
                if state.ecmg_open.insert(c.id.clone(), open) == Some(true) && !open {
                    let why = match &c.ecmg {
                        EcmgLink::Down(w) => w.clone(),
                        _ => "the channel closed".to_owned(),
                    };
                    for (publisher, service_id, s) in &scrambled {
                        if s.cas.iter().any(|(id, _, _)| *id == c.id) {
                            let what = service_id
                                .map_or_else(String::new, |sid| format!("service {sid}: "));
                            events.push((
                                publisher.clone(),
                                "ecmg_down",
                                format!(
                                    "{what}ECMG of {} is down ({why}); the crypto period is \
                                     extended until it is back",
                                    c.id
                                ),
                            ));
                        }
                    }
                }
            }
            state.emm.retain(|id, _| status.iter().any(|c| &c.id == id));
            state.emm_clients.retain(|k, _| seen_clients.contains(k));
            state
                .ecmg_open
                .retain(|id, _| status.iter().any(|c| &c.id == id));
            let mut seen = Vec::new();
            for (publisher, service_id, s) in &scrambled {
                let key = (publisher.clone(), *service_id);
                let now = s.stats.extended.get();
                if let Some(prev) = state.extended.insert(key.clone(), now)
                    && now > prev
                {
                    let what =
                        service_id.map_or_else(String::new, |sid| format!("service {sid}: "));
                    events.push((
                        publisher.clone(),
                        "cp_extended",
                        format!(
                            "{what}crypto period extended: no ECM for the next control word \
                             in time"
                        ),
                    ));
                }
                seen.push(key);
            }
            state.extended.retain(|k, _| seen.contains(k));
        }
        for (publisher, kind, reason) in events {
            self.event(&publisher, kind, "", None, reason);
        }
    }

    /// One sample: response-time history and events from changed counters.
    pub fn sample(&self) {
        self.sample_simulcrypt();
        let live = self
            .inner
            .registry
            .service()
            .map(|s| s.softcams())
            .unwrap_or_default();
        let streams = self.inner.registry.all();
        let mut events: Vec<(String, &'static str, String, Option<String>, String)> = Vec::new();
        {
            let mut guard = self.state();
            let state = &mut *guard;
            let mut went_down = Vec::new();
            for s in &live {
                let answers = s.stats.ecm_ok + s.stats.ecm_empty;
                let prev = state.answers.insert(s.id.clone(), answers);
                let value = if prev.is_some_and(|p| answers > p) {
                    s.stats.last_ms.unwrap_or(0).max(1)
                } else {
                    0
                };
                let h = state.history.entry(s.id.clone()).or_default();
                if h.len() >= ECM_HISTORY {
                    h.pop_front();
                }
                h.push_back(value);
                let connected = s.state == Some(CamState::Connected);
                if state.connected.insert(s.id.clone(), connected) == Some(true) && !connected {
                    went_down.push(s.id.clone());
                }
            }
            state
                .history
                .retain(|id, _| live.iter().any(|s| &s.id == id));
            state
                .answers
                .retain(|id, _| live.iter().any(|s| &s.id == id));
            state
                .connected
                .retain(|id, _| live.iter().any(|s| &s.id == id));

            let mut seen = Vec::new();
            for (stream, inputs) in &streams {
                for i in inputs.iter() {
                    let key = (stream.clone(), i.input.clone());
                    let snap = i.stats.snapshot();
                    let cam = i.cam.as_ref().map(|c| c.snapshot());
                    let marks = InputMarks {
                        bad_key: snap.bad_key,
                        timeouts: cam.as_ref().map_or(0, |c| c.timeouts),
                    };
                    // An input seen for the first time reports what happened since it started.
                    {
                        let prev = state.inputs.insert(key.clone(), marks).unwrap_or_default();
                        if marks.bad_key > prev.bad_key {
                            events.push((
                                stream.clone(),
                                "bad_key",
                                i.input.clone(),
                                None,
                                "The key does not descramble the stream; asking again".to_owned(),
                            ));
                        }
                        // A change of the softcam in charge is reported by the softcam service itself
                        // (`softcam_failover`, `softcam_recovered` on the stream event bus).
                        if marks.timeouts > prev.timeouts {
                            events.push((
                                stream.clone(),
                                "cw_timeout",
                                i.input.clone(),
                                None,
                                format!(
                                    "{} ECM request(s) timed out",
                                    marks.timeouts - prev.timeouts
                                ),
                            ));
                        }
                    }
                    if let Some(active) = cam.as_ref().and_then(|c| c.active_cam.as_ref())
                        && went_down.contains(active)
                    {
                        events.push((
                            stream.clone(),
                            "cam_down",
                            i.input.clone(),
                            None,
                            format!("Softcam {active} is down"),
                        ));
                    }
                    seen.push(key);
                }
            }
            state.inputs.retain(|k, _| seen.contains(k));
        }
        for (stream, kind, input, from, reason) in events {
            self.event(&stream, kind, &input, from, reason);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_cas::DescrambleStats;

    #[test]
    fn badge_follows_the_active_input() {
        let stats = Arc::new(DescrambleStats::new());
        let input = InputCas {
            input: "a".into(),
            mode: DescrambleMode::Biss,
            stats: Arc::clone(&stats),
            cam: None,
            cams: Vec::new(),
            source: DescrambleSource::Input,
        };
        assert_eq!(badge(None, false, false), CaBadge::Clear);
        assert_eq!(badge(None, true, true), CaBadge::ScrambledOut);
        assert_eq!(badge(Some(&input), true, false), CaBadge::Clear, "off");
        assert_eq!(
            badge(Some(&input), false, false),
            CaBadge::Clear,
            "a clear input needs no key"
        );
        let info = descramble_info(&input, true, false);
        assert_eq!(info.mode, DescrambleModeInfo::Biss);
        assert!(info.hardware_verified);
        assert_eq!(info.key, KeyStateInfo::Missing);
    }
}
