//! Conditional access in the API (task 8.7): [`CasHub`] turns what the engine publishes in
//! its [`CasRegistry`] (the descrambling handles of every stream, and the softcam service)
//! into the DTOs of `GET /softcams`, the `descramble` block of the stream status, the `ca`
//! badge of the stream rows and the WebSocket topic `cas`.
//!
//! The hub task samples once per second: it keeps a minute of ECM response times per softcam
//! and turns changes of the counters into `stream.event`s (`bad_key`, `cam_switch`,
//! `cw_timeout`, `cam_down`). Everything else is computed on request.
//!
//! Only counters, states, PIDs and CAIDs leave this module; keys, control words, ECM and EMM
//! content, passwords and DES keys never do (CAS-AD-10): none of the types read here holds
//! them.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gammity_cas::cam::SoftcamSnapshot;
use gammity_cas::newcamd::CamState;
use gammity_cas::{
    CasRegistry, DescrambleMode, DescrambleSnapshot, DescrambleState, InputCas, KeyStatus,
};
use gammity_config::ConfigStore;
use gammity_config::model::SoftcamType;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::dto::{
    CaBadge, CasSnapshot, DescrambleEcmInfo, DescrambleInfo, DescrambleModeInfo,
    DescrambleStateInfo, KeyStateInfo, SoftcamEcmStats, SoftcamInfo, SoftcamState, SoftcamUser,
    StreamEventInfo,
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
        ecm: cam.map(|c| DescrambleEcmInfo {
            requests: c.requests,
            ok: c.ok,
            empty: c.empty,
            timeouts: c.timeouts,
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

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct InputMarks {
    bad_key: u64,
    switches: u64,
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
}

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
        }
    }

    /// Runs the sampling task until `cancel`.
    pub fn spawn(&self, cancel: CancellationToken) {
        let hub = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    _ = tick.tick() => hub.sample(),
                }
            }
        });
    }

    fn event(&self, stream: &str, kind: &str, input: &str, from: Option<String>, reason: String) {
        let _ = self.inner.relay.send(Arc::new(StreamEventInfo {
            stream: stream.to_owned(),
            kind: kind.to_owned(),
            input: Some(input.to_owned()),
            from,
            reason,
            at_ms: now_ms(),
        }));
    }

    /// One sample: response-time history and events from changed counters.
    pub fn sample(&self) {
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
                        switches: cam.as_ref().map_or(0, |c| c.cam_switches),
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
                        if marks.switches > prev.switches {
                            let to = cam
                                .as_ref()
                                .and_then(|c| c.active_cam.clone())
                                .unwrap_or_default();
                            events.push((
                                stream.clone(),
                                "cam_switch",
                                i.input.clone(),
                                None,
                                format!("Softcam {to} took over"),
                            ));
                        }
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
